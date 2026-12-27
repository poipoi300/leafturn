//! Issue #170: the palette tier, the patterned and custom canvases, token
//! provenance, icon packs and look packs.

use std::{fs, path::Path};

use lt_theme::{
    BackgroundMode, BrushType, CHECK, CHECK_DARK, CanvasColors, ColorToken, CustomBackground, Icon,
    LookPack, OptIn, OriginKind, ReaderTheme, ThemeSet, contrast, hex, over,
};
use serde_json::{Value, json};

fn document(variant: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({ "themes": [variant] })).unwrap()
}

#[test]
fn palette_entries_resolve_for_tokens_with_alpha_and_chains() {
    let set = ThemeSet::load(&document(json!({
        "mode": "dark",
        "palette": {
            "Ink": "#F0F0F0",
            "Accent": "$palette.Brand",
            "Brand": "#1188DD",
            "Accent.Soft": "$palette.Accent / 0.25",
            "Surface": "neutral-900",
        },
        "leafturn": {
            "osd.background": "$palette.Surface",
            "osd.foreground": "$palette.Ink",
            "list.current.background": "$palette.Accent.Soft",
            "list.focus.border": "$palette.Accent / 1",
            "list.current.indicator": "$palette.Ink",
        },
    })))
    .unwrap();
    let theme = &set.variants()[0];
    assert_eq!(
        theme.color(ColorToken::OsdForeground),
        [0xF0, 0xF0, 0xF0, 255]
    );
    assert_eq!(
        theme.color(ColorToken::ListCurrentBackground),
        [0x11, 0x88, 0xDD, 64]
    );
    assert_eq!(
        theme.color(ColorToken::ListFocusBorder),
        [0x11, 0x88, 0xDD, 255]
    );
    // The palette is kept as written for an editor.
    assert_eq!(
        set.source()["themes"][0]["palette"]["Accent.Soft"],
        "$palette.Accent / 0.25"
    );
}

#[test]
fn invalid_palettes_name_the_entry_and_the_reason() {
    for (variant, message) in [
        (json!({"palette": []}), "palette must be an object"),
        (
            json!({"palette": {"a b": "#fff"}}),
            "palette.a b: invalid palette name",
        ),
        (json!({"palette": {"A": 3}}), "palette.A: invalid value 3"),
        (
            json!({"palette": {"A": "nope"}}),
            "palette.A: invalid value",
        ),
        (
            json!({"palette": {"A": "$palette.B", "B": "$palette.A"}}),
            "cycle: palette.A -> palette.B -> palette.A",
        ),
        (
            json!({"palette": {"A": "$palette.Missing"}}),
            "palette.A: reference $palette.Missing requires a palette colour",
        ),
        (
            json!({"palette": {"A": "$osd.foreground"}}),
            "palette.A: reference $osd.foreground requires a palette colour",
        ),
        (
            json!({"palette": {"A": "#fff", "B": "$palette.A / 2"}}),
            "palette.B: invalid alpha modifier",
        ),
        (
            json!({"leafturn": {"osd.background": "$palette.Missing"}}),
            "osd.background: reference $palette.Missing requires a palette colour",
        ),
        (
            json!({"palette": {"A": "#fff"}, "leafturn": {"viewer.gutter": "$palette.A"}}),
            "viewer.gutter: reference $palette.A requires a known token of the same type",
        ),
    ] {
        let error = ThemeSet::load(&document(variant.clone())).unwrap_err();
        assert!(error.contains(message), "{variant}: {error}");
    }
}

#[test]
fn checkerboard_squares_are_linted_like_black_and_white() {
    // This ink passes on black and white. The darker light-checkerboard
    // square brings its contrast below the text minimum.
    let error = ThemeSet::load(&document(json!({
        "leafturn": {
            "viewer.background": "#000000",
            "osd.background": "#00000000",
            "osd.foreground": "#757575"
        },
    })))
    .unwrap_err();
    assert!(error.contains("contrast on Check is"), "{error}");
    let theme = ReaderTheme::default();
    for (mode, checker) in [
        (BackgroundMode::Check, CHECK),
        (BackgroundMode::CheckDark, CHECK_DARK),
    ] {
        let surface = theme.osd_background(mode);
        assert_eq!(surface, theme.osd_over(checker.even));
        for square in checker.colors() {
            let surface = theme.osd_over(square);
            let ink = over(theme.color(ColorToken::OsdForeground), surface);
            assert!(contrast(ink, surface) >= 4.5, "{mode:?}");
        }
    }
}

#[test]
fn every_canvas_paints_its_configured_colour() {
    let theme = ReaderTheme::default();
    let colors = CanvasColors {
        black: [1, 2, 3, 255],
        white: [250, 251, 252, 255],
        custom: CustomBackground {
            brush: BrushType::ImageTile,
            color: [9, 8, 7, 255],
            image: Some("tile.png".into()),
        },
        ..CanvasColors::default()
    };
    let viewer = theme.color(ColorToken::ViewerBackground);
    for (mode, expected) in [
        (BackgroundMode::Themed, viewer),
        (BackgroundMode::Auto, viewer),
        (BackgroundMode::Black, [1, 2, 3, 255]),
        (BackgroundMode::White, [250, 251, 252, 255]),
        (BackgroundMode::Check, CHECK.even),
        (BackgroundMode::CheckDark, CHECK_DARK.even),
        (BackgroundMode::Custom, [9, 8, 7, 255]),
    ] {
        assert_eq!(theme.canvas(mode, &colors), expected, "{mode:?}");
    }
    assert_eq!(
        theme.background(BackgroundMode::Custom),
        lt_theme::LIGHT_GRAY
    );
    assert_eq!(hex([0x12, 0xAB, 0x00, 255]), "#12AB00");
    assert_eq!(hex([0x12, 0xAB, 0x00, 0x80]), "#12AB0080");
}

#[test]
fn provenance_names_the_line_and_expression_of_each_token() {
    let text = br##"{
  name: "Lines",
  themes: [
    {name: "first", colors: {background: "#f0f0f0"}},
    {
      name: "second", mode: "dark",
      colors: {foreground: "#eeeeee"},
      palette: {
        Ink: "#fafafa",
      },
      leafturn: {
        "osd.foreground": "$palette.Ink",
        "list.focus.border": "$osd.foreground / 0.5",
        "viewer.gutter": 12,
      },
    },
  ],
}"##;
    let set = ThemeSet::load(text).unwrap();
    let first = set.provenance(0);
    let canvas = first.color(ColorToken::ViewerBackground);
    assert_eq!(canvas.kind, OriginKind::Kit("colors.background"));
    assert_eq!(canvas.line, Some(4));
    assert_eq!(canvas.expression, "#f0f0f0");
    let surface = first.color(ColorToken::OsdBackground);
    assert_eq!(surface.kind, OriginKind::Default);
    assert_eq!(surface.expression, "$viewer.background");
    assert_eq!(surface.line, None);

    let second = set.provenance(1);
    let focus = second.color(ColorToken::ListFocusBorder);
    assert_eq!(focus.kind, OriginKind::Token);
    assert_eq!(focus.line, Some(13));
    let chain: Vec<_> = second
        .chain("list.focus.border")
        .into_iter()
        .map(|(name, origin)| (name, origin.line))
        .collect();
    assert_eq!(
        chain,
        [
            ("list.focus.border".to_owned(), Some(13)),
            ("osd.foreground".to_owned(), Some(12)),
            ("palette.Ink".to_owned(), Some(9)),
        ]
    );
    assert_eq!(second.palette("Ink").unwrap().kind, OriginKind::Palette);
    assert_eq!(second.token("viewer.gutter").unwrap().expression, "12");
    assert_eq!(second.token("motion.transition").unwrap().expression, "120");
    // The Kit foreground was overridden by the token, so the token wins.
    assert_eq!(
        second.color(ColorToken::OsdForeground).kind,
        OriginKind::Token
    );
    assert_eq!(set.variant_for(true), Some(1));
    assert_eq!(set.variant_for(false), Some(0));
    assert_eq!(set.font_family(0), None);
    // A parsed value has no lines.
    let parsed = ThemeSet::from_value(
        serde_json::from_slice(&document(json!({
            "colors": {"foreground": "#111111"}, "font.family": "Inter"
        })))
        .unwrap(),
    )
    .unwrap();
    let ink = parsed.provenance(0).color(ColorToken::OsdForeground);
    assert_eq!(ink.kind, OriginKind::Kit("colors.foreground"));
    assert_eq!(ink.line, None);
    assert_eq!(parsed.font_family(0), Some("Inter"));
    assert_eq!(parsed.variant_for(true), None);
    assert_eq!(
        ColorToken::from_key("osd.foreground"),
        Some(ColorToken::OsdForeground)
    );
    assert_eq!(ColorToken::from_key("osd.nope"), None);
}

const SVG: &str =
    r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M1 1h14v14z"/></svg>"#;
const THEME: &str = r##"{name: "Paper look", themes: [
  {name: "Paper light", colors: {background: "#f4f1ea", foreground: "#222222"}, "font.family": "Paper Sans"},
  {name: "Paper dark", mode: "dark", colors: {background: "#1c1814", foreground: "#eeeeee"}},
]}"##;
const KEYMAP: &str = "schema_version = 1\n[Shortcuts]\n";

fn write(root: &Path, relative: &str, bytes: &[u8]) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

#[test]
fn look_packs_offer_layout_and_keymap_only_behind_opt_in() {
    let pack = tempfile::tempdir().unwrap();
    let root = pack.path();
    write(root, "theme.json", THEME.as_bytes());
    write(root, "icons/loading.svg", SVG.as_bytes());
    write(root, "icons/settings.svg", b"<html>not an icon</html>");
    write(root, "fonts/PaperSans.ttf", &[0, 1, 0, 0, 1, 2, 3]);
    write(root, "fonts/readme.txt", b"hello");
    write(root, "fonts/Fake.otf", b"wOFF");
    write(
        root,
        "layout.toml",
        b"schema_version = 1\n[panels]\npage_list = true\nfilmstrip = false\n",
    );
    write(root, "keymap.toml", KEYMAP.as_bytes());
    let look = LookPack::open(root).unwrap();
    assert_eq!(look.name(), "Paper look");
    assert_eq!(look.root(), root);
    assert_eq!(look.theme_path(), root.join("theme.json"));
    assert_eq!(look.theme().variants().len(), 2);
    assert_eq!(look.theme().font_family(0), Some("Paper Sans"));
    assert_eq!(look.icons().svg(Icon::Loading, b"bundled"), SVG.as_bytes());
    assert_eq!(look.icons().svg(Icon::Settings, b"bundled"), b"bundled");
    assert_eq!(look.fonts().len(), 1);
    assert_eq!(look.fonts()[0].name, "PaperSans.ttf");
    let diagnostics = look.diagnostics().join("\n");
    for expected in [
        "icons/settings.svg: is not an SVG document",
        "fonts/readme.txt: not a .ttf, .otf or .ttc font",
        "fonts/Fake.otf: not a TrueType or OpenType font",
    ] {
        assert!(diagnostics.contains(expected), "{diagnostics}");
    }

    // Nothing behavioural is reachable without opting in to it.
    assert!(look.offers_layout() && look.offers_keymap());
    assert_eq!(look.layout(OptIn::default()), None);
    assert_eq!(look.keymap(OptIn::default()), None);
    let keymap_only = OptIn {
        keymap: true,
        ..OptIn::default()
    };
    assert_eq!(look.layout(keymap_only), None);
    assert_eq!(look.keymap(keymap_only), Some(KEYMAP));
    let layout_only = OptIn {
        layout: true,
        ..OptIn::default()
    };
    assert_eq!(look.keymap(layout_only), None);
    assert_eq!(look.layout(layout_only).unwrap().page_list, Some(true));
    assert_eq!(look.layout(layout_only).unwrap().filmstrip, Some(false));
}

#[test]
fn look_pack_files_cannot_leave_the_pack() {
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "secret.svg", SVG.as_bytes());
    let pack = tempfile::tempdir().unwrap();
    let root = pack.path();
    write(root, "theme.json", THEME.as_bytes());
    #[cfg(unix)]
    let secret = outside.path().join("secret.svg");
    write(
        root,
        "icons/icons.json",
        serde_json::to_string(&json!({"icons": {
            "loading": "../../secret.svg",
            "settings": {"file": "/secret.svg", "tint": "osd.foreground"},
            "system": {"file": "linked.svg"},
            "light": {"file": "nested/ok.svg", "tint": "list.focus.border"},
            "dark": {"file": "nested/ok.svg", "tint": "not.a.token"},
            "file": {"tint": "osd.foreground"},
            "spinner": "x.svg",
        }}))
        .unwrap()
        .as_bytes(),
    );
    write(root, "icons/nested/ok.svg", SVG.as_bytes());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret, root.join("icons/linked.svg")).unwrap();
        std::os::unix::fs::symlink(&secret, root.join("fonts-link")).unwrap();
        fs::create_dir_all(root.join("fonts")).unwrap();
        std::os::unix::fs::symlink(&secret, root.join("fonts/linked.ttf")).unwrap();
        std::os::unix::fs::symlink(&secret, root.join("layout.toml")).unwrap();
    }
    let look = LookPack::open(root).unwrap();
    let diagnostics = look.diagnostics().join("\n");
    for expected in [
        "loading file \"../../secret.svg\" must not contain empty, . or .. parts",
        "must be relative",
        "icons.json: spinner is not an icon the reader paints",
        "icons.json: file needs a file",
        "tint \"not.a.token\" is not a colour token; using osd.foreground",
    ] {
        assert!(diagnostics.contains(expected), "{expected}: {diagnostics}");
    }
    #[cfg(unix)]
    for expected in [
        "icons/linked.svg: is a link",
        "fonts/linked.ttf: is a link",
        "layout.toml: is a link",
    ] {
        assert!(diagnostics.contains(expected), "{expected}: {diagnostics}");
    }
    assert!(look.icons().icon(Icon::Loading).is_none());
    assert!(look.icons().icon(Icon::System).is_none());
    assert_eq!(look.icons().tint(Icon::Light), ColorToken::ListFocusBorder);
    assert_eq!(look.icons().tint(Icon::Dark), ColorToken::OsdForeground);
    assert_eq!(
        look.icons().icon(Icon::Light).unwrap().file,
        "icons/nested/ok.svg"
    );
    assert!(!look.offers_layout());

    // A folder linked from inside the pack still resolves outside it.
    #[cfg(unix)]
    {
        let linked = tempfile::tempdir().unwrap();
        let root = linked.path();
        write(root, "theme.json", THEME.as_bytes());
        fs::create_dir_all(root.join("icons")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("icons/out")).unwrap();
        write(
            root,
            "icons/icons.json",
            br#"{"icons": {"loading": "out/secret.svg"}}"#,
        );
        let look = LookPack::open(root).unwrap();
        assert!(
            look.diagnostics()
                .join("\n")
                .contains("icons/out/secret.svg: icons/out is a link"),
            "{:?}",
            look.diagnostics()
        );
        assert!(look.icons().icon(Icon::Loading).is_none());
    }

    // A folder linked to another folder of the same pack is refused too, so
    // no path is ever followed through a link.
    #[cfg(unix)]
    {
        let linked = tempfile::tempdir().unwrap();
        let root = linked.path();
        write(root, "theme.json", THEME.as_bytes());
        write(root, "art/ok.svg", SVG.as_bytes());
        fs::create_dir_all(root.join("icons")).unwrap();
        std::os::unix::fs::symlink(root.join("art"), root.join("icons/art")).unwrap();
        write(
            root,
            "icons/icons.json",
            br#"{"icons": {"loading": "art/ok.svg"}}"#,
        );
        let look = LookPack::open(root).unwrap();
        assert!(
            look.diagnostics()
                .join("\n")
                .contains("icons/art/ok.svg: icons/art is a link"),
            "{:?}",
            look.diagnostics()
        );
        assert!(look.icons().icon(Icon::Loading).is_none());
    }

    // A dangling link in place of the manifest is reported, not taken for a
    // pack without one that falls back to icons by name.
    #[cfg(unix)]
    {
        let dangling = tempfile::tempdir().unwrap();
        let root = dangling.path();
        write(root, "theme.json", THEME.as_bytes());
        write(root, "icons/loading.svg", SVG.as_bytes());
        std::os::unix::fs::symlink(
            outside.path().join("gone.json"),
            root.join("icons/icons.json"),
        )
        .unwrap();
        let look = LookPack::open(root).unwrap();
        assert!(
            look.diagnostics()
                .join("\n")
                .contains("icons/icons.json: is a link"),
            "{:?}",
            look.diagnostics()
        );
        assert!(look.icons().icon(Icon::Loading).is_none());
    }
}

#[test]
fn a_look_pack_needs_a_valid_theme() {
    let pack = tempfile::tempdir().unwrap();
    let root = pack.path();
    assert!(
        LookPack::open(&root.join("missing"))
            .unwrap_err()
            .contains("not a look pack folder")
    );
    assert!(LookPack::open(root).unwrap_err().contains("theme.json"));
    write(root, "theme.json", b"{themes: []}");
    assert!(LookPack::open(root).unwrap_err().contains("nonempty array"));
    // Without a name the folder names the pack; an unusable manifest, layout
    // or keymap is left out and reported.
    write(root, "theme.json", br#"{"themes": [{}]}"#);
    write(root, "icons/icons.json", b"{icons: 3}");
    write(root, "layout.toml", b"schema_version = 9");
    write(root, "keymap.toml", b"not = = toml");
    fs::create_dir_all(root.join("fonts/sub")).unwrap();
    let look = LookPack::open(root).unwrap();
    assert_eq!(look.name(), root.file_name().unwrap().to_string_lossy());
    let diagnostics = look.diagnostics().join("\n");
    for expected in [
        "icons.json: icons must be an object",
        "layout.toml: schema_version must be 1",
        "keymap.toml:",
    ] {
        assert!(diagnostics.contains(expected), "{expected}: {diagnostics}");
    }
    assert!(!look.offers_keymap() && !look.offers_layout());
    write(root, "icons/icons.json", b"{");
    write(root, "keymap.toml", &[0xFF, 0xFE]);
    fs::remove_dir_all(root.join("fonts")).unwrap();
    write(root, "fonts", b"");
    let look = LookPack::open(root).unwrap();
    let diagnostics = look.diagnostics().join("\n");
    for expected in [
        "keymap.toml: is not UTF-8 text",
        "icons/icons.json:",
        "fonts: is not a folder",
    ] {
        assert!(diagnostics.contains(expected), "{expected}: {diagnostics}");
    }
}

#[test]
fn a_look_pack_may_hold_a_neeview_theme_based_on_a_file_beside_it() {
    let pack = tempfile::tempdir().unwrap();
    let root = pack.path();
    write(
        root,
        "theme.json",
        br#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "base.json", "Colors": {"Control.Accent": "Firebrick"}}"#,
    );
    write(
        root,
        "base.json",
        br#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "themes://LightTheme.json"}"#,
    );
    let look = LookPack::open(root).unwrap();
    assert_eq!(
        look.theme().variants()[0].color(ColorToken::ListFocusBorder),
        [178, 34, 34, 255]
    );
    write(
        root,
        "theme.json",
        br#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "../escape.json"}"#,
    );
    assert!(
        LookPack::open(root)
            .unwrap_err()
            .contains("must not contain empty, . or .. parts")
    );
}
