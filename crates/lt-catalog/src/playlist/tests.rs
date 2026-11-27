use super::*;

fn item(path: &str, name: Option<&str>, invalid: bool) -> PlaylistFileItem {
    PlaylistFileItem {
        path: path.to_owned(),
        name: name.map(str::to_owned),
        invalid,
    }
}

fn parse(text: &str) -> Result<PlaylistFile, PlaylistError> {
    PlaylistFile::parse(text.as_bytes())
}

/// What NeeView 46.3 writes for a playlist: System.Text.Json, indented, CRLF.
const NEEVIEW_FILE: &str = "{\r\n  \"Format\": \"NeeView.Playlist/2.0.1\",\r\n  \"Items\": [\r\n    {\r\n      \"Path\": \"D:\\\\Manga\\\\Vol 02.zip\\\\012.jpg\"\r\n    },\r\n    {\r\n      \"Path\": \"D:\\\\Manga\\\\Vol 02.zip\\\\013.jpg\",\r\n      \"Name\": \"見開き \\\"best\\\"\"\r\n    },\r\n    {\r\n      \"Path\": \"D:\\\\Manga\\\\Vol 02.zip\\\\012.jpg\"\r\n    },\r\n    {\r\n      \"Path\": \"F:\\\\Removed\\\\gone.cbz\\\\001.png\",\r\n      \"Invalid\": true\r\n    }\r\n  ]\r\n}";

#[test]
fn a_neeview_2_0_1_file_round_trips_byte_for_byte_with_its_repeated_entries() {
    let file = PlaylistFile::parse(NEEVIEW_FILE.as_bytes()).unwrap();
    assert_eq!(file.format, PlaylistFormat::current());
    assert_eq!(
        file.items,
        [
            item(r"D:\Manga\Vol 02.zip\012.jpg", None, false),
            item(
                r"D:\Manga\Vol 02.zip\013.jpg",
                Some("見開き \"best\""),
                false
            ),
            item(r"D:\Manga\Vol 02.zip\012.jpg", None, false),
            item(r"F:\Removed\gone.cbz\001.png", None, true),
        ]
    );
    assert_eq!(String::from_utf8(file.to_bytes()).unwrap(), NEEVIEW_FILE);
}

#[test]
fn an_empty_playlist_writes_an_empty_item_list() {
    let bytes = PlaylistFile::new(Vec::new()).to_bytes();
    assert_eq!(
        String::from_utf8(bytes.clone()).unwrap(),
        "{\r\n  \"Format\": \"NeeView.Playlist/2.0.1\",\r\n  \"Items\": []\r\n}"
    );
    assert_eq!(PlaylistFile::parse(&bytes).unwrap().items, []);
}

#[test]
fn written_strings_escape_as_relaxed_json_escaping_does() {
    let tricky = "a\u{1}b\u{7f}c\u{85}d\u{2028}e😀f/g\th\u{8}\u{c}\n\r\\\"ü\u{a0}\u{3000}\u{e000}\u{feff}\u{ad}\u{200b}<&'";
    let bytes = PlaylistFile::new(vec![item(tricky, Some(""), false)]).to_bytes();
    let text = String::from_utf8(bytes.clone()).unwrap();
    assert!(
        text.contains(concat!(
            r#""Path": "a\u0001b\u007Fc\u0085d\u2028e\uD83D\uDE00f/g\th\b\f\n\r\\\"ü"#,
            r"\u00A0\u3000\uE000\uFEFF",
            "\u{ad}\u{200b}<&'\""
        )),
        "{text}"
    );
    assert!(
        text.contains(r#""Name": """#),
        "an empty name is kept: {text}"
    );
    let read = PlaylistFile::parse(&bytes).unwrap();
    assert_eq!(read.items, [item(tricky, Some(""), false)]);
}

#[test]
fn the_legacy_string_list_reads_as_a_current_playlist() {
    let file = parse(
        r#"{"Format": "NeeViewPlaylist.1", "Items": ["\\\\Nas\\Comics\\a.zip", "\\\\nas\\comics\\b.zip"]}"#,
    )
    .unwrap();
    assert_eq!(file.format, PlaylistFormat::current());
    assert_eq!(
        file.items,
        [
            item(r"\\Nas\Comics\a.zip", None, false),
            item(r"\\nas\comics\b.zip", None, false),
        ],
        "the converted list takes the 2.0.1 initializer, so its roots stay as written"
    );
}

#[test]
fn files_before_2_0_1_give_each_unc_root_its_first_spelling() {
    let items = r#""Items": [
        {"Path": "\\\\Server\\Share\\a.zip"},
        {"Path": "\\\\server\\SHARE\\b.zip"},
        {"Path": "D:\\c.zip"},
        {"Path": "\\\\SERVER\\share"}
    ]"#;
    let normalized = [
        item(r"\\Server\Share\a.zip", None, false),
        item(r"\\Server\Share\b.zip", None, false),
        item(r"D:\c.zip", None, false),
        item(r"\\Server\Share", None, false),
    ];
    let old = parse(&format!(
        r#"{{"Format": "NeeView.Playlist/2.0.0", {items}}}"#
    ))
    .unwrap();
    assert_eq!(old.format.version, (2, 0, 0));
    assert_eq!(old.items, normalized);

    let alpha = parse(&format!(
        r#"{{"Format": "NeeView.Playlist/45.0.3981", {items}}}"#
    ))
    .unwrap();
    assert_eq!(
        alpha.format.version,
        (2, 0, 0),
        "45.0 alpha 4's stamp means 2.0.0"
    );
    assert_eq!(alpha.items, normalized);

    let current = parse(&format!(
        r#"{{"Format": "NeeView.Playlist/2.0.1", {items}}}"#
    ))
    .unwrap();
    assert_eq!(current.items[1], item(r"\\server\SHARE\b.zip", None, false));
}

#[test]
fn a_root_normalized_through_the_path_setter_clears_invalid() {
    let file = parse(
        r#"{"Format": "NeeView.Playlist/2.0.0", "Items": [
            {"Path": "\\\\Server\\Share\\a.zip", "Invalid": true},
            {"Path": "\\\\server\\SHARE\\b.zip", "Invalid": true},
            {"Path": "\\\\Server\\Share\\c.zip", "Invalid": true}
        ]}"#,
    )
    .unwrap();
    assert_eq!(
        file.items,
        [
            item(r"\\Server\Share\a.zip", None, true),
            item(r"\\Server\Share\b.zip", None, false),
            item(r"\\Server\Share\c.zip", None, true),
        ],
        "only a path the normalization changed loses its flag"
    );
}

#[test]
fn unc_roots_are_cut_by_utf16_units_as_dotnet_substring_cuts_them() {
    assert_eq!(after_utf16_units("😀abc", 2), "abc");
    assert_eq!(
        after_utf16_units("😀abc", 1),
        "abc",
        "a split pair is left whole"
    );
    assert_eq!(after_utf16_units("ab", 5), "");
    assert_eq!(unc_root(r"\\server"), None);
    assert_eq!(unc_root(r"D:\server\share"), None);
    assert_eq!(unc_root(r"\\\srv\share\x"), Some(r"\\srv\share".to_owned()));
}

#[test]
fn a_missing_format_is_the_initializer_and_later_versions_read_as_2_0_1() {
    let missing = parse(r#"{"Items": [{"Path": "D:\\a.zip"}]}"#).unwrap();
    assert_eq!(missing.format, PlaylistFormat::current());
    assert_eq!(missing.items, [item(r"D:\a.zip", None, false)]);
    assert_eq!(parse("{}").unwrap().items, []);

    let later = parse(
        r#"{"Format": " NeeView.Playlist / 3. +1 ", "Items": [{"Path": "\\\\A\\b\\c"}, {"Path": "\\\\a\\B\\d"}]}"#,
    )
    .unwrap();
    assert_eq!(later.format.to_string(), "NeeView.Playlist/3.1.0");
    assert_eq!(
        later.items[1].path, r"\\a\B\d",
        "a later file's roots stay as written"
    );
    let bare = parse(r#"{"Format": "NeeView.Playlist", "Items": [{"Path": "\\\\A\\b\\c"}, {"Path": "\\\\a\\B\\d"}]}"#).unwrap();
    assert_eq!(bare.format.version, (0, 0, 0));
    assert_eq!(bare.items[1].path, r"\\A\b\d");
}

#[test]
fn null_and_malformed_formats_are_refused() {
    for (text, found) in [(r#"{"Format": null}"#, "null"), (r#"{"Format": 2}"#, "2")] {
        assert!(
            matches!(parse(text), Err(PlaylistError::Document(DocumentError::FormatType(json))) if json == found),
            "{text}"
        );
    }
    for stamp in ["NeeView.Playlist/2.x.1", "NeeView.Playlist/2..1"] {
        let text = format!(r#"{{"Format": "{stamp}"}}"#);
        assert!(
            matches!(parse(&text), Err(PlaylistError::Document(DocumentError::FormatNumber(found))) if found == stamp),
            "{text}"
        );
    }
    assert_eq!(
        PlaylistFile::from_value(&serde_json::json!([])).unwrap_err(),
        DocumentError::Shape {
            at: "$".into(),
            expected: "an object",
            found: serde_json::json!([]),
        }
    );
    assert!(matches!(parse("{ nope"), Err(PlaylistError::Json(_))));
    assert_eq!(
        parse(r#"{"Format": "NeeView.Playlist/-1.0.0"}"#)
            .unwrap()
            .format
            .version,
        (-1, 0, 0),
        "a version component is a signed .NET integer"
    );
}

#[test]
fn another_kind_of_file_reads_as_a_playlist_as_neeview_reads_it() {
    let items = r#""Items": [{"Path": "\\\\A\\b\\c"}, {"Path": "\\\\a\\B\\d"}]"#;
    for (format, normalized) in [
        ("NeeView.History/46.3.0", true),
        ("neeview.playlist/9.0.0", true),
        ("NEEVIEW.PLAYLIST/0.0.0", false),
        ("Other/1.0.0", false),
        ("", true),
    ] {
        let file = parse(&format!(r#"{{"Format": "{format}", {items}}}"#)).unwrap();
        let expected = if normalized { r"\\A\b\d" } else { r"\\a\B\d" };
        assert_eq!(file.items[1].path, expected, "{format:?}");
        assert_eq!(
            file.format.name,
            format.split('/').next().unwrap(),
            "the stamp keeps its own family"
        );
    }
}

#[test]
fn values_neeview_cannot_deserialize_fail_the_whole_file() {
    for (text, place, found) in [
        (r#"{"Items": null}"#, "Items", "null"),
        (r#"{"Items": {}}"#, "Items", "{}"),
        (r#"{"Items": ["D:\\a.zip"]}"#, "Items[0]", r#""D:\\a.zip""#),
        (r#"{"Items": [{"Path": null}]}"#, "Items[0].Path", "null"),
        (
            r#"{"Items": [{"Path": "a", "Name": 3}]}"#,
            "Items[0].Name",
            "3",
        ),
        (
            r#"{"Items": [{"Path": "a", "Invalid": "yes"}]}"#,
            "Items[0].Invalid",
            r#""yes""#,
        ),
        (
            r#"{"Items": [{"Path": "a", "Invalid": null}]}"#,
            "Items[0].Invalid",
            "null",
        ),
        (
            r#"{"Format": "NeeViewPlaylist.1", "Items": [{}]}"#,
            "Items[0]",
            "{}",
        ),
    ] {
        let error = parse(text).unwrap_err();
        let found: Value = serde_json::from_str(found).unwrap();
        assert!(
            matches!(&error, PlaylistError::Document(DocumentError::Shape { at, found: value, .. })
                if at == place && *value == found),
            "{text}: {error}"
        );
    }
}

#[test]
fn properties_apply_in_document_order_as_neeviews_setters_run() {
    let file = parse(
        r#"{"Items": [
            {"Invalid": true, "Path": "D:\\a.zip"},
            {"Path": "D:\\b.zip", "Invalid": true},
            {"Invalid": true, "Path": ""},
            {"Path": "D:\\c.zip", "Name": null, "Unknown": [1]}
        ]}"#,
    )
    .unwrap();
    assert_eq!(
        file.items,
        [
            item(r"D:\a.zip", None, false),
            item(r"D:\b.zip", None, true),
            item("", None, true),
            item(r"D:\c.zip", None, false),
        ]
    );
}

#[test]
fn hand_edited_files_with_comments_trailing_commas_and_a_bom_are_read() {
    let file = PlaylistFile::parse(
        b"\xEF\xBB\xBF{ // mine\n \"Format\": \"NeeView.Playlist/2.0.1\", \"Items\": [{\"Path\": \"D:\\\\a.zip\",},], }",
    )
    .unwrap();
    assert_eq!(file.items, [item(r"D:\a.zip", None, false)]);
}

#[test]
fn entries_that_share_a_page_share_one_mark_and_each_counts_toward_the_limit() {
    let marks = SliderMarks::new(10, [7, 2, 7, 12]);
    assert_eq!(marks.pages(), [2, 7]);
    assert!(marks.is_marked(7));
    assert!(!marks.is_marked(3));
    assert_eq!(marks.track_positions(false), [2.0 / 9.0, 7.0 / 9.0]);
    assert_eq!(marks.track_positions(true), [7.0 / 9.0, 2.0 / 9.0]);

    let crowded = SliderMarks::new(2_000, (0..SLIDER_MARK_LIMIT).map(|index| index % 3));
    assert_eq!(crowded.pages(), [0, 1, 2]);
    assert!(
        crowded.track_positions(false).is_empty(),
        "NeeView counts entries, repeats included, against its limit"
    );
    let just_under = SliderMarks::new(2_000, 0..SLIDER_MARK_LIMIT - 1);
    assert_eq!(
        just_under.track_positions(false).len(),
        SLIDER_MARK_LIMIT - 1
    );
    assert!(SliderMarks::new(1, [0]).track_positions(false).is_empty());
}

#[test]
fn in_book_moves_go_to_the_nearest_mark_with_wrap_and_terminals() {
    let marks = SliderMarks::new(10, [3, 6]);
    assert_eq!(marks.near(0, Direction::Forward, false, false), Some(3));
    assert_eq!(marks.near(3, Direction::Forward, false, false), Some(6));
    assert_eq!(marks.near(6, Direction::Forward, false, false), None);
    assert_eq!(marks.near(6, Direction::Forward, true, false), Some(3));
    assert_eq!(marks.near(6, Direction::Forward, false, true), Some(9));
    assert_eq!(marks.near(9, Direction::Forward, true, true), Some(0));
    assert_eq!(marks.near(6, Direction::Backward, false, false), Some(3));
    assert_eq!(marks.near(3, Direction::Backward, false, false), None);
    assert_eq!(marks.near(3, Direction::Backward, true, false), Some(6));
    assert_eq!(marks.near(3, Direction::Backward, false, true), Some(0));
    assert_eq!(marks.near(0, Direction::Backward, true, true), Some(9));

    let unmarked = SliderMarks::new(10, []);
    assert!(!unmarked.can_move(false));
    assert!(unmarked.can_move(true));
    assert_eq!(unmarked.near(4, Direction::Forward, false, false), None);
    assert_eq!(unmarked.near(4, Direction::Forward, false, true), Some(9));
    assert_eq!(unmarked.near(4, Direction::Backward, false, true), Some(0));
    assert!(marks.can_move(false));

    let ends = SliderMarks::new(10, [0, 9]);
    assert_eq!(ends.near(0, Direction::Forward, false, true), Some(9));
    assert_eq!(
        SliderMarks::new(1, [0]).near(0, Direction::Forward, true, true),
        None
    );
}

#[test]
fn a_stored_name_that_is_the_file_name_names_nothing_of_its_own() {
    for (path, name, given) in [
        (r"D:\a.zip\001.jpg", Some("001.jpg"), None),
        (r"D:\a.zip\001.jpg", Some("cover"), Some("cover")),
        (r"D:\a.zip/sub//001.jpg\", Some("001.jpg"), None),
        ("/srv/b.cbz", Some("b.cbz"), None),
        (r"D:\", Some("D:"), None),
        (r"D:\a.zip", None, None),
        (r"D:\a.zip", Some(""), Some("")),
        ("", Some(""), None),
    ] {
        assert_eq!(
            item(path, name, false).given_name(),
            given,
            "{path:?} {name:?}"
        );
    }
}
