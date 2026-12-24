//! Issue #170: NeeView `NeeView.Theme/1.0.0` import keeps references and
//! `Key/0.5` opacity expressions, and reports what it cannot import.

use std::collections::BTreeMap;

use lt_theme::{ColorToken, OriginKind, ThemeSet, neeview};
use serde_json::Value;

const BUILT_INS: [(&str, &str); 5] = [
    ("Dark", include_str!("../../data/neeview/DarkTheme.json")),
    ("Light", include_str!("../../data/neeview/LightTheme.json")),
    (
        "HighContrast",
        include_str!("../../data/neeview/HighContrastTheme.json"),
    ),
    (
        "DarkMonochrome",
        include_str!("../../data/neeview/DarkMonochromeTheme.json"),
    ),
    (
        "LightMonochrome",
        include_str!("../../data/neeview/LightMonochromeTheme.json"),
    ),
];

fn no_files(name: &str) -> Result<Vec<u8>, String> {
    Err(format!("{name} is not here"))
}

fn import(text: &str) -> Result<neeview::Imported, String> {
    neeview::import(text.as_bytes(), "Imported", no_files)
}

/// The resolved palette, as Leafturn's resolver reads the imported document.
fn leafturn_palette(document: &Value) -> BTreeMap<String, [u8; 4]> {
    let palette = document["themes"][0]["palette"].as_object().unwrap();
    palette
        .keys()
        .map(|name| {
            let mut probe = document.clone();
            probe["themes"][0]["leafturn"]["list.hover.background"] =
                Value::String(format!("$palette.{name}"));
            let set = ThemeSet::from_value(probe).unwrap();
            (
                name.clone(),
                set.variants()[0].color(ColorToken::ListHoverBackground),
            )
        })
        .collect()
}

#[test]
fn every_built_in_theme_imports_passes_the_lint_and_matches_neeview() {
    for (name, text) in BUILT_INS {
        let imported = import(text).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(imported.colors.len(), neeview::KEYS.len(), "{name}");
        let set = ThemeSet::from_value(imported.document.clone())
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let variant = &imported.document["themes"][0];
        let dark = name != "Light" && name != "LightMonochrome";
        assert_eq!(
            variant["mode"],
            if dark { "dark" } else { "light" },
            "{name}"
        );
        // Leafturn's resolver agrees with NeeView's, to the rounding of
        // alpha: NeeView truncates once, Leafturn rounds at each link.
        let ours = leafturn_palette(&imported.document);
        for (key, theirs) in &imported.colors {
            let mine = ours[key];
            assert_eq!(mine[..3], theirs[..3], "{name} {key}");
            assert!(
                mine[3].abs_diff(theirs[3]) <= 2,
                "{name} {key}: {mine:?} {theirs:?}"
            );
        }
        let theme = &set.variants()[0];
        assert_eq!(
            theme.color(ColorToken::OsdForeground),
            imported.colors["Panel.Foreground"],
            "{name}"
        );
    }
}

#[test]
fn references_and_opacities_are_kept_as_palette_expressions() {
    let dark = import(BUILT_INS[0].1).unwrap();
    let palette = &dark.document["themes"][0]["palette"];
    for (key, expected) in [
        ("Window.Background", "#000000"),
        ("Window.Border", "#80808000"),
        ("Window.ActiveTitle", "$palette.Window.Foreground"),
        ("Window.InactiveTitle", "$palette.Window.ActiveTitle / 0.5"),
        (
            "Item.MouseOver.Background",
            "$palette.Control.Accent / 0.15",
        ),
        // An empty value is the fallback NeeView paints, as a reference.
        ("Control.Foreground", "$palette.Window.Foreground"),
        ("Button.Border", "$palette.Button.Background"),
    ] {
        assert_eq!(palette[key], expected, "{key}");
    }
    let tokens = &dark.document["themes"][0]["leafturn"];
    assert_eq!(tokens["osd.background"], "$palette.Panel.Background");
    assert_eq!(tokens["list.focus.border"], "$palette.Control.Focus");
    assert_eq!(
        dark.document["themes"][0]["colors"]["background"],
        "#000000"
    );
    assert_eq!(
        dark.document["themes"][0]["neeview"]["format"],
        neeview::FORMAT
    );
    assert_eq!(dark.colors["Window.InactiveTitle"], [0xF0, 0xF0, 0xF0, 127]);

    // Editing one key restyles every token that follows it.
    let mut edited = dark.document.clone();
    edited["themes"][0]["palette"]["Control.Accent"] = "#22AA44".into();
    let set = ThemeSet::from_value(edited).unwrap();
    assert_eq!(
        set.variants()[0].color(ColorToken::ListFocusBorder),
        [0x22, 0xAA, 0x44, 255]
    );
    assert_eq!(
        set.variants()[0].color(ColorToken::ListHoverBackground),
        [0x22, 0xAA, 0x44, 38]
    );
}

#[test]
fn based_on_merges_bundled_themes_and_files_and_records_where_keys_came_from() {
    let custom = r#"{
  "Format": "NeeView.Theme/1.0.0",
  "FormatManual": "https://neelabo.github.io/NeeView/theme.html",
  "BasedOn": "themes://DarkTheme.json",
  "Colors": {
    "Control.Accent": "Tomato",
    "Panel.Note": "Panel.Foreground/0.6"
  }
}"#;
    let imported = import(custom).unwrap();
    assert_eq!(imported.colors["Control.Accent"], [255, 99, 71, 255]);
    assert_eq!(imported.colors["Control.Focus"], [255, 99, 71, 255]);
    assert_eq!(imported.origins["Control.Accent"], (Some(6), None));
    let (line, file) = &imported.origins["Window.Background"];
    assert_eq!(file.as_deref(), Some("themes://DarkTheme.json"));
    assert!(line.is_some());
    assert_eq!(
        imported.document["themes"][0]["neeview"]["based_on"],
        "themes://DarkTheme.json"
    );

    // A theme loaded straight from its file keeps NeeView's lines.
    let set = ThemeSet::load(custom.as_bytes()).unwrap();
    let provenance = set.provenance(0);
    let focus = provenance.chain("list.focus.border");
    let names: Vec<_> = focus.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "list.focus.border",
            "palette.Control.Focus",
            "palette.Control.Accent"
        ]
    );
    let accent = focus[2].1;
    assert_eq!(accent.kind, OriginKind::Palette);
    assert_eq!((accent.line, accent.file.as_deref()), (Some(6), None));
    assert_eq!(focus[1].1.file.as_deref(), Some("themes://DarkTheme.json"));

    // A file chain resolves through the caller, and a theme with no
    // BasedOn starts from NeeView's defaults.
    let child = r##"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "parent.json",
        "Colors": {"Window.Foreground": "#FFDDDDDD"}}"##;
    let parent = r##"{"Format": "NeeView.Theme/1.0.0",
        "Colors": {"Window.Background": "#FF101010", "Panel.Background": "#FF202020"}}"##;
    let imported = neeview::import(child.as_bytes(), "Child", |name| {
        assert_eq!(name, "parent.json");
        Ok(parent.as_bytes().to_vec())
    })
    .unwrap();
    assert_eq!(
        imported.colors["Window.Foreground"],
        [0xDD, 0xDD, 0xDD, 255]
    );
    assert_eq!(
        imported.colors["Window.Background"],
        [0x10, 0x10, 0x10, 255]
    );
    // Unset elements are NeeView's default grey.
    assert_eq!(imported.colors["Menu.Border"], [0x80, 0x80, 0x80, 255]);
    assert_eq!(
        imported.origins["Window.Background"],
        (Some(2), Some("parent.json".to_owned()))
    );
    assert_eq!(
        imported.origins["Menu.Border"],
        (None, Some("NeeView defaults".to_owned()))
    );
    ThemeSet::from_value(imported.document).unwrap();
}

#[test]
fn links_to_keys_outside_neeviews_list_follow_its_fallbacks() {
    let text = r#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "themes://LightTheme.json",
        "Colors": {"Panel.Note": "Custom.Background/0.5", "Panel.Header": "Custom.Foreground"}}"#;
    let imported = import(text).unwrap();
    let palette = &imported.document["themes"][0]["palette"];
    assert_eq!(palette["Panel.Note"], "$palette.Custom.Background / 0.5");
    assert_eq!(palette["Custom.Background"], "$palette.Window.Background");
    assert_eq!(palette["Custom.Foreground"], "$palette.Window.Foreground");
    assert_eq!(imported.colors["Panel.Note"], [255, 255, 255, 127]);
    ThemeSet::from_value(imported.document).unwrap();
}

#[test]
fn invalid_neeview_themes_are_reported_clearly() {
    let theme =
        |colors: &str| format!(r#"{{"Format": "NeeView.Theme/1.0.0", "Colors": {colors}}}"#);
    for (text, message) in [
        ("[]".to_owned(), "must be an object"),
        (r#"{"Colors": {}}"#.to_owned(), "Format must name"),
        (r#"{"Format": 3}"#.to_owned(), "Format must name"),
        (
            r#"{"Format": "NeeView.Theme/2.0.0"}"#.to_owned(),
            "\"NeeView.Theme/2.0.0\" is not supported",
        ),
        (
            r#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": 3}"#.to_owned(),
            "BasedOn must be a string",
        ),
        (
            r#"{"Format": "NeeView.Theme/1.0.0", "Colors": []}"#.to_owned(),
            "Colors must be an object",
        ),
        (
            theme(r#"{"Window.Border": 3}"#),
            "Colors.Window.Border: expected a string",
        ),
        (
            theme(r##"{"Window.Border": "#GG"}"##),
            "Colors.Window.Border: \"#GG\" is not a colour or a key",
        ),
        (
            theme(r#"{"Window.Border": "Red/2"}"#),
            "Colors.Window.Border: opacity \"2\" must be a number from 0 to 1",
        ),
        (
            theme(r#"{"Button.Border": "Nowhere.Thing"}"#),
            "Button.Border: no such key Nowhere.Thing",
        ),
        (
            theme(r#"{"Panel.Background": "Panel.Border", "Panel.Border": ""}"#),
            "circular reference: Panel.Background -> Panel.Border -> Panel.Background",
        ),
        (
            theme(r#"{"A.B": "A.C", "A.C": "A.B"}"#),
            "circular reference: A.B -> A.C -> A.B",
        ),
        (
            theme(r#"{"Spaced Key.Background": "Red"}"#),
            "Spaced Key.Background: not a name Leafturn can keep",
        ),
        (
            r#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "themes://Missing.json"}"#.to_owned(),
            "BasedOn \"themes://Missing.json\" is not a NeeView theme",
        ),
        (
            r#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "other.json"}"#.to_owned(),
            "BasedOn \"other.json\": other.json is not here",
        ),
    ] {
        let error = import(&text).unwrap_err();
        assert!(error.contains(message), "{text}: {error}");
    }
    // A BasedOn chain that loops, or one that is broken further down.
    let looping = r#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "a.json"}"#;
    let error = neeview::import(looping.as_bytes(), "Loop", |_| {
        Ok(looping.as_bytes().to_vec())
    })
    .unwrap_err();
    assert!(
        error.contains("circular BasedOn: a.json -> a.json"),
        "{error}"
    );
    let deep = |name: &str| -> Result<Vec<u8>, String> {
        let next: usize = name.trim_end_matches(".json").parse().unwrap();
        Ok(format!(
            r#"{{"Format": "NeeView.Theme/1.0.0", "BasedOn": "{}.json"}}"#,
            next + 1
        )
        .into_bytes())
    };
    let error = neeview::import(
        br#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "0.json"}"#,
        "Deep",
        deep,
    )
    .unwrap_err();
    assert!(error.contains("nests more than"), "{error}");
    for (base, message) in [("{", "BasedOn \"b.json\":"), ("[]", "must be an object")] {
        let error = neeview::import(
            br#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "b.json"}"#,
            "Broken",
            |_| Ok(base.as_bytes().to_vec()),
        )
        .unwrap_err();
        assert!(error.contains(message), "{base}: {error}");
    }
    let error = neeview::import(
        br#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "b.json"}"#,
        "Broken",
        |_| Ok(vec![0xFF, b'{', b'}']),
    )
    .unwrap_err();
    assert!(!error.is_empty());
    assert!(neeview::import(b"{", "Bad", no_files).is_err());
    // Without a folder, a theme read from memory cannot follow a file BasedOn.
    assert!(
        ThemeSet::load(br#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "x.json"}"#)
            .unwrap_err()
            .contains("cannot be read beside a theme in memory")
    );
    // A null value is NeeView's empty value, and a null BasedOn none at all.
    let imported = import(
        r#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "  ", "Colors": {"Panel.Border": null}}"#,
    )
    .unwrap();
    assert_eq!(
        imported.document["themes"][0]["palette"]["Panel.Border"],
        "$palette.Panel.Background"
    );
    assert!(neeview::is_neeview(
        &serde_json::json!({"Format": "NeeView.Theme/1.0.0"})
    ));
    assert!(!neeview::is_neeview(&serde_json::json!({"themes": []})));
    import(r#"{"Format": "NeeView.Theme/1.0.0", "Colors": null, "BasedOn": null}"#).unwrap();
}

#[test]
fn a_theme_file_reads_its_based_on_from_its_own_folder_only() {
    let folder = tempfile::tempdir().unwrap();
    let parent = r##"{"Format": "NeeView.Theme/1.0.0",
        "Colors": {"Window.Background": "#FF101010", "Panel.Background": "#FF202020"}}"##;
    std::fs::write(folder.path().join("parent.json"), parent).unwrap();
    let child = folder.path().join("child.json");
    std::fs::write(
        &child,
        r##"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "parent.json",
        "Colors": {"Window.Foreground": "#FFDDDDDD"}}"##,
    )
    .unwrap();
    let set = ThemeSet::read(&child).unwrap();
    let origin = set.provenance(0).palette("Window.Background").unwrap();
    assert_eq!(
        (origin.line, origin.file.as_deref()),
        (Some(2), Some("parent.json"))
    );

    // A BasedOn that leaves the folder is refused, and so is a missing file.
    let escape = folder.path().join("escape.json");
    std::fs::write(
        &escape,
        r#"{"Format": "NeeView.Theme/1.0.0", "BasedOn": "../parent.json"}"#,
    )
    .unwrap();
    let error = ThemeSet::read(&escape).unwrap_err();
    assert!(error.contains(".."), "{error}");
    let error = ThemeSet::read(&folder.path().join("missing.json")).unwrap_err();
    assert!(!error.is_empty());
    // A Kit theme in the working folder reads as before.
    let kit = folder.path().join("kit.json");
    std::fs::write(&kit, r#"{"themes": [{"name": "Kit"}]}"#).unwrap();
    assert_eq!(ThemeSet::read(&kit).unwrap().variants().len(), 1);

    // A theme file past the size limit is refused before it is parsed.
    let huge = folder.path().join("huge.json");
    let padding = " ".repeat(usize::try_from(lt_theme::MAX_THEME_BYTES).unwrap());
    std::fs::write(
        &huge,
        format!(r#"{{"themes": [{{"name": "Kit"}}]}}{padding}"#),
    )
    .unwrap();
    let error = ThemeSet::read(&huge).unwrap_err();
    assert!(error.contains("larger than"), "{error}");
}
