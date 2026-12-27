//! The public theme contract, including the two issue #47 ledger tests.

use std::time::{Duration, Instant};

use lt_theme::{BackgroundMode, ColorToken, LengthToken, ReaderTheme, ThemeSet, theme_schema};
use serde_json::{Value, json};

const KIT: &[u8] = include_bytes!("../fixtures/kit-default.json");
const EXTENSION: &[u8] = br##"{
    // Unknown values belong to their author. Keep names and nested objects.
    future: [false, {revision: 3}], themes: [{mode: 'dark',
        colors: {foreground: 'white', 'future.color': 42},
        leafturn: {
            'osd.foreground': '$viewer.background / 0.95',
            'viewer.background': 'oklch(100% 0 0)',
            'osd.background': 'hsl(0 0% 0%)',
            'viewer.gutter': 12.5,
            'motion.transition': '$motion.reduced',
            'plugin.motion': {values: [1,2,3]},
        },
    },],
}"##;

fn document(tokens: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({"themes":[{"leafturn": tokens}]})).unwrap()
}

#[test]
fn kit_theme_resolves_dense_tokens_and_preserves_unknown_keys() {
    let set = ThemeSet::load(KIT).unwrap();
    assert_eq!(set.source(), &serde_json::from_slice::<Value>(KIT).unwrap());
    let [light, dark] = set.variants() else {
        panic!("both Kit variants")
    };
    assert_eq!(light.color(ColorToken::ViewerBackground), [255; 4]);
    assert_eq!(dark.color(ColorToken::OsdBackground), [10, 10, 10, 255]);
    assert_eq!(dark.color(ColorToken::OsdForeground), [250, 250, 250, 255]);
    assert_eq!(dark.length(LengthToken::ViewerGutter), 8.0);
    assert_eq!(dark.transition(false), Duration::from_millis(120));
    assert_eq!(dark.transition(true), Duration::ZERO);
    for theme in [light, dark] {
        assert_eq!(theme.background(BackgroundMode::Black), [0, 0, 0, 255]);
        assert_eq!(theme.background(BackgroundMode::White), [255; 4]);
    }

    let extended = ThemeSet::load(EXTENSION).unwrap();
    let theme = &extended.variants()[0];
    assert_eq!(theme.background(BackgroundMode::Themed), [255; 4]);
    assert_eq!(theme.color(ColorToken::OsdForeground), [255, 255, 255, 242]);
    assert_eq!(theme.length(LengthToken::ViewerGutter), 12.5);
    assert_eq!(theme.transition(false), Duration::ZERO);
    let round_trip = ThemeSet::load(&serde_json::to_vec(extended.source()).unwrap()).unwrap();
    let src = round_trip.source();
    assert_eq!(src["future"], json!([false, {"revision":3}]));
    assert_eq!(src["themes"][0]["colors"]["future.color"], 42);
    assert_eq!(
        src["themes"][0]["leafturn"]["plugin.motion"],
        json!({"values":[1,2,3]})
    );
    assert_eq!(
        src["themes"][0]["leafturn"]["osd.foreground"],
        "$viewer.background / 0.95"
    );
    assert_eq!(round_trip.variants(), extended.variants());
}

#[test]
fn invalid_theme_reports_cycles_and_contrast_failures() {
    for (tokens, message) in [
        (
            json!({"viewer.background":"$osd.background"}),
            "viewer.background -> osd.background -> viewer.background",
        ),
        (
            json!({"viewer.gutter":"$viewer.gutter"}),
            "viewer.gutter -> viewer.gutter",
        ),
        (
            json!({"osd.foreground":"$extension.missing"}),
            "$extension.missing",
        ),
        (json!({"viewer.gutter":"$osd.foreground"}), "same type"),
        (
            json!({"viewer.background":"#eeeeee","osd.foreground":"#dddddd"}),
            "osd.foreground / osd.background contrast",
        ),
        (json!({"osd.foreground":"#00000030"}), "contrast"),
        (
            json!({"osd.background":"white/0","osd.foreground":"black"}),
            "Black",
        ),
        (json!({"viewer.gutter":-1}), "viewer.gutter"),
        (json!({"motion.transition":0.5}), "motion.transition"),
        (
            json!({"motion.transition":4294967296_u64}),
            "motion.transition",
        ),
        (
            json!({"motion.reduced":"$motion.transition"}),
            "motion.reduced must resolve to zero",
        ),
        (
            json!({"motion.transition":"$motion.reduced / 1"}),
            "alpha modifier",
        ),
        (
            json!({"osd.background":"$viewer.background / NaN"}),
            "alpha modifier",
        ),
        (json!({"osd.foreground":null}), "osd.foreground"),
        (
            json!({"list.focus.border":"$osd.background"}),
            "list.focus.border / osd.background contrast on Themed is 1.00:1 (requires 3:1)",
        ),
        (
            json!({"osd.background":"white/0","osd.foreground":"#767676","list.current.indicator":"#444"}),
            "list.current.indicator / osd.background contrast on Black",
        ),
        (
            json!({"list.hover.background":"$viewer.gutter"}),
            "same type",
        ),
    ] {
        let error = ThemeSet::load(&document(tokens)).unwrap_err();
        assert!(error.contains(message), "{message}: {error}");
    }
    for (bytes, message) in [
        ("{!", "not JSON"),
        ("[]", "theme set"),
        ("{themes:[]}", "nonempty array"),
        ("{themes:[{}],name:1}", "name"),
        ("{themes:[{}],author:1}", "author"),
        ("{themes:[{},0]}", "themes[1]"),
        ("{themes:[{name:null}]}", "name"),
        ("{themes:[{mode:'night'}]}", "mode"),
        ("{themes:[{colors:1}]}", "colors"),
        ("{themes:[{leafturn:[]}]}", "leafturn"),
        ("{themes:[{colors:{foreground:4}}]}", "colors.foreground"),
    ] {
        assert!(
            ThemeSet::load(bytes.as_bytes())
                .unwrap_err()
                .contains(message)
        );
    }
    let mut active = ThemeSet::load(EXTENSION).unwrap();
    let reload = |active: &mut ThemeSet, bytes| -> Result<(), String> {
        *active = ThemeSet::load(bytes)?;
        Ok(())
    };
    assert!(
        reload(
            &mut active,
            b"{themes:[{}, {leafturn:{'viewer.gutter':false}}]}"
        )
        .is_err()
    );
    assert_eq!(active.variants()[0].length(LengthToken::ViewerGutter), 12.5);
}

#[test]
fn kit_gradients_and_palette_scaling_supply_the_reader_solid_color() {
    for (input, expected) in [
        (
            "linear-gradient(to top right, gray-500 20%, #fff 90%)",
            [107, 114, 128, 255],
        ),
        (
            "linear-gradient(45deg, gray-424, white)",
            [107, 114, 128, 255],
        ),
        ("linear-gradient(gray, white)", [107, 114, 128, 255]),
        ("black/50", [127, 127, 127, 255]),
        ("#abc", [170, 187, 204, 255]),
        ("violet-950", [46, 16, 101, 255]),
    ] {
        let bytes = document(json!({"viewer.background":input,"osd.background":"white"}));
        let theme = ThemeSet::load(&bytes).unwrap();
        assert_eq!(
            theme.variants()[0].background(BackgroundMode::Themed),
            expected
        );
    }
    for invalid in [
        "no-such-color",
        "white/102",
        "hsl(hsl(0 0% 0%))",
        "linear-gradient(#fff, )",
        "linear-gradient(zzz, #000, white)",
        "linear-gradient(#fff 30% extra, #000)",
        "linear-gradient(#fff, #000, #fff)",
        "linear-gradient(#fff, #000 NaN%)",
    ] {
        assert!(
            ThemeSet::load(&document(json!({"osd.background":invalid}))).is_err(),
            "{invalid}"
        );
    }
    let builtin = ReaderTheme::default();
    assert_eq!(
        builtin.background(BackgroundMode::Themed),
        [0x12, 0x14, 0x17, 255]
    );
    assert_eq!(builtin.length(LengthToken::ViewerGutter), 8.0);
}

#[test]
fn list_row_tokens_default_to_the_status_text_and_accept_overrides() {
    let set = ThemeSet::load(KIT).unwrap();
    let dark = &set.variants()[1];
    let ink = |alpha| [250, 250, 250, alpha];
    for (token, expected) in [
        (ColorToken::ListCurrentBackground, ink(31)),
        (ColorToken::ListCurrentIndicator, ink(255)),
        (ColorToken::ListFocusBorder, ink(255)),
        (ColorToken::ListHoverBackground, ink(20)),
        (ColorToken::ListPressedBackground, ink(36)),
    ] {
        assert_eq!(dark.color(token), expected, "{token:?}");
    }
    let builtin = ReaderTheme::default();
    let defaults = ThemeSet::load(&document(json!({
        "viewer.background": "#121417", "osd.foreground": "#E6E9EC"
    })))
    .unwrap();
    assert_eq!(defaults.variants()[0], builtin);

    let custom = ThemeSet::load(&document(json!({
        "list.current.background": "#11223344",
        "list.current.indicator": "#203040",
        "list.focus.border": "$list.current.indicator / 0.9",
        "list.hover.background": "#55667788",
        "list.pressed.background": "#99aabbcc",
    })))
    .unwrap();
    let theme = &custom.variants()[0];
    assert_eq!(
        theme.color(ColorToken::ListCurrentBackground),
        [0x11, 0x22, 0x33, 0x44]
    );
    assert_eq!(
        theme.color(ColorToken::ListFocusBorder),
        [0x20, 0x30, 0x40, 230]
    );
    assert_eq!(
        theme.color(ColorToken::ListHoverBackground),
        [0x55, 0x66, 0x77, 0x88]
    );
    assert_eq!(
        theme.color(ColorToken::ListPressedBackground),
        [0x99, 0xaa, 0xbb, 0xcc]
    );
}

#[test]
fn references_to_the_canvas_inherit_its_opaque_paint_color() {
    let set = ThemeSet::load(br#"{"themes":[{"colors":{"background":"black/50"}}]}"#).unwrap();
    let theme = &set.variants()[0];
    assert_eq!(
        theme.color(ColorToken::ViewerBackground),
        [127, 127, 127, 255]
    );
    assert_eq!(
        theme.color(ColorToken::OsdBackground),
        theme.color(ColorToken::ViewerBackground)
    );
}

#[test]
fn only_kits_named_scales_are_accepted_as_palette_colors() {
    for key in ["slate-500", "zinc-500", "stone-500"] {
        assert!(
            ThemeSet::load(&document(
                json!({"viewer.background": key, "osd.background":"white"})
            ))
            .unwrap_err()
            .contains("viewer.background: invalid value"),
            "{key}"
        );
    }
}

#[test]
fn published_schema_matches_the_token_ids() {
    assert_eq!(
        include_str!("../../data/reader-theme.schema.json"),
        format!("{:#}\n", theme_schema())
    );
}

#[test]
#[ignore = "run with --release --ignored --nocapture on a reference profile"]
fn full_kit_theme_resolves_within_five_milliseconds() {
    let mut times = Vec::with_capacity(500);
    for _ in 0..500 {
        let start = Instant::now();
        std::hint::black_box(ThemeSet::load(std::hint::black_box(KIT)).unwrap());
        times.push(start.elapsed());
    }
    times.sort_unstable();
    let p95 = times[474];
    println!(
        "500 whole Kit theme sets, parse + resolve + validate: p50={:?}, p95={p95:?}, max={:?}",
        times[249], times[499]
    );
    assert!(p95 < Duration::from_millis(5));
}

#[test]
fn relaxed_numbers_cannot_silently_erase_extension_data() {
    for literal in ["NaN", "-Infinity", "1e999"] {
        let text = format!("{{themes:[{{}}], extra:{{v:[{literal}]}}}}");
        assert!(ThemeSet::load(text.as_bytes()).is_err(), "{text}");
    }
}
