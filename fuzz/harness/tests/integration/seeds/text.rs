//! Hand-edited configuration: `settings.toml`, `keymap.toml`, theme sets in
//! JSON and JSON5, and NeeView profiles in the harness's `@@ name` layout.
//!
//! These seeds are text to pre-commit, so its hygiene hooks would rewrite a
//! seed that ends a line in whitespace or the file in anything but one
//! newline; the corpus test `seeds_survive_the_hygiene_hooks` holds every
//! checked-in seed to that.

use std::path::Path;

use lt_core::book_setting::{AutoRotate, BookSetting, PageMode, PageSortMode, ReadOrder};
use lt_core::notice::ShowMessageStyle;
use lt_core::reading::PageEndAction;
use lt_settings::native::{
    FilmStripSettings, HistorySettings, NativeSettings, PdfArchiveSettings, SliderSettings,
};
use lt_theme::{BackgroundMode, ThemeType};

use crate::seeds::Seeds;
use crate::seeds::archives::{lf, profile_files};

const VERSION: &str = "schema_version = 1\n";
const BOOK_TABLE: &str = "BookSetting";
const BOOK: &str = "neeview-46.3-book-setting-config";

/// A settings table with the baseline every present table must name.
fn table(name: &str, source: &str, body: &str) -> String {
    format!("\n[{name}]\ndefault_source = \"{source}\"\n{body}")
}

/// `open` and `close` repeated `depth` times around `core`, then a newline.
fn nested(open: &str, core: &str, close: &str, depth: usize) -> String {
    format!("{}{core}{}\n", open.repeat(depth), close.repeat(depth))
}

/// Each float the settings schema reads, as `(seed, table, baseline, key)`.
const FLOATS: [(&str, &str, &str, &str); 8] = [
    ("nan-base-scale", BOOK_TABLE, BOOK, "BaseScale"),
    (
        "nan-angle-frequency",
        "View",
        "neeview-46.3-view-config",
        "AngleFrequency",
    ),
    (
        "nan-view-origin-ratio",
        "View",
        "neeview-46.3-view-config",
        "ViewOriginCenterRatio",
    ),
    (
        "nan-scroll-duration",
        "View",
        "neeview-46.3-view-config",
        "ScrollDuration",
    ),
    (
        "nan-page-move-duration",
        "View",
        "neeview-46.3-view-config",
        "PageMoveDuration",
    ),
    (
        "nan-auto-intensity",
        "Background",
        "leafturn-1-background-config",
        "AutoIntensity",
    ),
    (
        "nan-film-strip-width",
        "FilmStrip",
        "neeview-46.3-film-strip-config",
        "ImageWidth",
    ),
    (
        "nan-slider-thickness",
        "Slider",
        "neeview-46.3-slider-config",
        "Thickness",
    ),
];

pub(crate) fn settings(seeds: &mut Seeds<'_>) {
    seeds.accepted("minimal", VERSION.into());
    let every = NativeSettings {
        current_book: BookSetting {
            page: "ch1\\004.jpg".into(),
            page_mode: PageMode::WidePage,
            read_order: ReadOrder::LeftToRight,
            divide_page: true,
            sort_mode: PageSortMode::Random,
            auto_rotate: AutoRotate::ForcedLeft,
            base_scale: 1.25,
            effect_profile_id: 2,
            ..BookSetting::default()
        },
        default_book: BookSetting {
            single_first_page: true,
            ..BookSetting::default()
        },
        page_end_action: PageEndAction::SeamlessLoop,
        theme: ThemeType::System,
        background: BackgroundMode::Auto,
        loading_page_visible: false,
        loading_style: ShowMessageStyle::TinyIconOnly,
        history: HistorySettings {
            is_save_history: false,
        },
        pdf: PdfArchiveSettings {
            render_size: (2560, 1440),
            ..PdfArchiveSettings::default()
        },
        film_strip: FilmStripSettings { image_width: 128.0 },
        slider: SliderSettings {
            is_enabled: false,
            thickness: 40.0,
            ..SliderSettings::default()
        },
        ..NativeSettings::default()
    };
    let written = every
        .to_toml()
        .expect("settings the reader holds can be written");
    seeds.accepted("every-table-as-the-reader-writes-it", written.into_bytes());
    let hand = [
        "# Edited by hand.\nschema_version = 1 # the only version\n",
        &table(
            BOOK_TABLE,
            BOOK,
            "SortMode = '''Random'''\nBookReadOrder = 'LeftToRight'\nBaseScale = 15e-1\n",
        ),
        &table(
            "Slider",
            "neeview-46.3-slider-config",
            "Thickness = +40.0\n",
        ),
    ]
    .concat();
    seeds.accepted("comments-and-literal-strings", hand.into_bytes());
    // A NaN would never compare equal to itself after a save.
    for (name, table_name, source, key) in FLOATS {
        let text = [
            VERSION,
            &table(table_name, source, &format!("{key} = nan\n")),
        ]
        .concat();
        seeds.rejected(name, text.into_bytes());
    }
    let edges = [
        VERSION,
        &table(BOOK_TABLE, BOOK, "BaseScale = 1.7976931348623157e308\n"),
        &table(
            "FilmStrip",
            "neeview-46.3-film-strip-config",
            "ImageWidth = 5e-324\n",
        ),
        &table("Slider", "neeview-46.3-slider-config", "Thickness = -0.0\n"),
    ]
    .concat();
    seeds.rejected("floats-beyond-their-ranges", edges.into_bytes());
    let digits = [
        VERSION,
        &table(
            "FilmStrip",
            "neeview-46.3-film-strip-config",
            "ImageWidth = 511.99999999999994\n",
        ),
        &table(
            "Slider",
            "neeview-46.3-slider-config",
            "Thickness = 15.000000000000002\n",
        ),
    ]
    .concat();
    seeds.accepted("floats-that-need-every-digit", digits.into_bytes());
    seeds.rejected("version-missing", table(BOOK_TABLE, BOOK, "").into_bytes());
    seeds.rejected("version-2", b"schema_version = 2\n".to_vec());
    seeds.rejected("version-as-a-string", b"schema_version = \"1\"\n".to_vec());
    seeds.rejected("version-as-a-float", b"schema_version = 1.0\n".to_vec());
    let unknown = [
        VERSION,
        "Unknown = true\n",
        &table(
            "FilmStrip",
            "neeview-46.3-film-strip-config",
            "ThumbnailSize = 96\n",
        ),
    ]
    .concat();
    seeds.rejected("unknown-and-retired-keys", unknown.into_bytes());
    let baseline = [VERSION, &table("View", "neeview-46.2-view-config", "")].concat();
    seeds.rejected("another-baseline", baseline.into_bytes());
    let array = format!("{VERSION}[[BookSetting]]\ndefault_source = \"{BOOK}\"\n");
    seeds.rejected("table-as-an-array-of-tables", array.into_bytes());
    let arrays = format!("{VERSION}Deep = {}", nested("[", "", "]", 20_000));
    seeds.rejected("arrays-20000-deep", arrays.into_bytes());
    let tables = format!("{VERSION}Deep = {}", nested("{ a = ", "1", " }", 5_000));
    seeds.rejected("inline-tables-5000-deep", tables.into_bytes());
    let dotted = format!("{VERSION}a{} = 1\n", ".a".repeat(10_000));
    seeds.rejected("dotted-key-10000-parts", dotted.into_bytes());
    let mut latin1 = VERSION.as_bytes().to_vec();
    latin1.extend(b"# caf\xe9 au lait\n");
    seeds.rejected("latin-1-comment", latin1);
}

/// A keymap document: the preset section, then `shortcuts`.
fn keymap_doc(shortcuts: &str) -> Vec<u8> {
    format!("{VERSION}\n[Shortcuts]\n{shortcuts}").into_bytes()
}

pub(crate) fn keymap(seeds: &mut Seeds<'_>) {
    seeds.accepted("minimal", VERSION.into());
    let documented = concat!(
        "schema_version = 1\n\n[Command]\nPresetInputScheme = \"TypeA\"\n",
        "PresetPageReadOrder = \"RightToLeft\"\n\n[Shortcuts]\n",
        "\"view.rotate.right\" = [\"Shift+r\", \"R\"]\n\"view.refit\" = []\n\n",
        "[Shortcuts.\"view.pan\"]\nViewScrollUp = [\"w\"]\n",
    );
    seeds.accepted("the-module-example", documented.into());
    let mouse = keymap_doc(concat!(
        "\"page.next\" = [\"Right\", \"Ctrl+LeftButton+WheelDown\", \"XButton2Click\"]\n",
        "\"page.previous\" = [\"Left\", \"RightButton+WheelUp\", \"XButton1Click\"]\n",
        "\"view.zoom.in\" = [\"Ctrl+WheelUp\", \"MiddleDoubleClick\"]\n",
        "\"app.palette\" = [\"Ctrl+Alt+Shift+Meta+p\"]\n",
    ));
    seeds.accepted("keys-buttons-and-wheels", mouse);
    let schemes = "schema_version = 1\n[Command]\nPresetInputScheme = \"TypeC\"\nPresetPageReadOrder = \"LeftToRight\"\n";
    seeds.accepted("scheme-c-left-to-right", schemes.into());
    seeds.rejected("unknown-command", keymap_doc("\"page.nope\" = []\n"));
    seeds.rejected(
        "unknown-modifier",
        keymap_doc("\"view.zoom.in\" = [\"Hyper+WheelUp\"]\n"),
    );
    seeds.rejected(
        "repeated-trigger",
        keymap_doc("\"view.zoom.in\" = [\"R\", \"r\"]\n"),
    );
    let scheme = "schema_version = 1\n[Command]\nPresetInputScheme = \"TypeD\"\n";
    seeds.rejected("unknown-scheme", scheme.into());
    seeds.rejected(
        "version-missing",
        b"[Shortcuts]\n\"view.refit\" = []\n".to_vec(),
    );
    let modifiers = format!("\"view.zoom.in\" = [\"{}A\"]\n", "Ctrl+".repeat(2_000));
    seeds.rejected("modifier-repeated-2000-times", keymap_doc(&modifiers));
    let deep = format!("\"view.zoom.in\" = {}", nested("[", "", "]", 20_000));
    seeds.rejected("arrays-20000-deep", keymap_doc(&deep));
    seeds.either(
        "non-ascii-keys",
        keymap_doc("\"view.zoom.in\" = [\"Ctrl+é\", \"ü\", \"Shift+ẞ\"]\n"),
    );
    let mut latin1 = keymap_doc("\"view.refit\" = []\n");
    latin1.extend(b"# caf\xe9\n");
    seeds.rejected("latin-1-comment", latin1);
}

fn repository(path: &str) -> Vec<u8> {
    lf(&Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(path))
}

/// A theme set of one variant with these `leafturn` tokens.
fn theme_with(tokens: &str) -> Vec<u8> {
    format!(
        "{{\"name\": \"Seed\", \"themes\": [{{\"name\": \"Seed Dark\", \"mode\": \"dark\", \
         \"colors\": {{\"background\": \"#101010\", \"foreground\": \"#F0F0F0\"}}, \
         \"leafturn\": {{{tokens}}}}}]}}\n"
    )
    .into_bytes()
}

pub(crate) fn theme(seeds: &mut Seeds<'_>) {
    seeds.accepted(
        "reader-themes",
        repository("crates/lt-ui/data/reader-themes.json"),
    );
    let json5 = concat!(
        "// A theme set edited by hand.\n{\n  name: 'Sepia',\n  author: null,\n  themes: [\n",
        "    {\n      name: \"Sepia Light\", mode: 'light',\n",
        "      colors: { background: '#F4ECD8', foreground: '#5B4636', },\n",
        "      leafturn: {\n        'osd.background': '#EFE6D0',\n",
        "        'list.current.indicator': '$osd.foreground',\n",
        "        'viewer.gutter': 0x10,\n        'motion.transition': +120,\n      },\n",
        "    },\n  ],\n}\n",
    );
    seeds.accepted("json5-comments-trailing-commas-and-bare-keys", json5.into());
    let commented = format!(
        "/* {} */\n{{\"themes\": [{{\"name\": \"Plain\"}}]}}\n",
        "[{".repeat(500)
    );
    seeds.accepted("brackets-inside-a-comment", commented.into_bytes());
    seeds.rejected(
        "reference-cycle",
        theme_with("\"osd.background\": \"$list.hover.background\", \"list.hover.background\": \"$osd.background\""),
    );
    seeds.rejected(
        "unknown-reference",
        theme_with("\"osd.background\": \"$no.such.token\""),
    );
    seeds.rejected(
        "infinity-and-nan-tokens",
        theme_with("\"viewer.gutter\": Infinity, \"motion.transition\": NaN"),
    );
    seeds.rejected(
        "numbers-out-of-range",
        theme_with("\"viewer.gutter\": 1e400, \"motion.transition\": 18446744073709551616"),
    );
    seeds.rejected(
        "negative-lengths",
        theme_with("\"viewer.gutter\": -24, \"motion.transition\": -1"),
    );
    let duplicate = "{\"name\": \"a\", \"name\": 5, \"themes\": [{\"name\": \"x\"}]}\n";
    seeds.either("duplicate-keys", duplicate.into());
    seeds.rejected(
        "no-themes",
        b"{\"name\": \"Empty\", \"themes\": []}\n".to_vec(),
    );
    seeds.rejected("not-an-object", b"[\"themes\"]\n".to_vec());
    let deep = format!(
        "{{\"themes\": {}",
        nested("[", "{\"name\": \"x\"}", "]", 4_000)
    )
    .replacen('\n', "}\n", 1);
    seeds.rejected("arrays-4000-deep", deep.into_bytes());
    let mut bom = "\u{feff}".as_bytes().to_vec();
    bom.extend(theme_with(""));
    seeds.either("byte-order-mark", bom);
    let separators =
        "// a comment ends at a line separator\u{2028}{\"themes\": [{\"name\": \"x\"}]}\n";
    seeds.either("line-separator-ends-a-comment", separators.into());
    let mut latin1 = b"{\"themes\": [{\"name\": \"caf".to_vec();
    latin1.extend(b"\xe9\"}]}\n");
    seeds.rejected("latin-1-string", latin1);
}

/// Files in the profile layout the harness splits on `@@ ` lines.
fn layout(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, contents) in files {
        out.extend(b"@@ ");
        out.extend(name.as_bytes());
        out.push(b'\n');
        out.extend(contents);
        if !contents.ends_with(b"\n") {
            out.push(b'\n');
        }
    }
    out
}

fn file(name: &str, contents: &str) -> (String, Vec<u8>) {
    (name.into(), contents.as_bytes().to_vec())
}

/// `text` as a JSON string.
fn quoted(text: &str) -> String {
    let mut out = String::from('"');
    for character in text.chars() {
        match character {
            '"' | '\\' => {
                out.push('\\');
                out.push(character);
            }
            control if control < ' ' => out.push_str(&format!("\\u{:04x}", u32::from(control))),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

pub(crate) fn profile(seeds: &mut Seeds<'_>) {
    let current = profile_files("neeview-46.3");
    seeds.accepted("current-profile", layout(&current));
    seeds.accepted("legacy-profile", layout(&profile_files("neeview-legacy")));
    let mut leaving = current.clone();
    leaving.extend([
        file("..\\..\\UserSetting.json", "{}"),
        file("/etc/passwd", "root:x:0:0"),
        file(
            "Playlists\\..\\..\\evil.nvpls",
            "{\"Format\": \"NeeView.Playlist/2.0.1\", \"Items\": []}",
        ),
        file(
            "Scripts\\C:\\Windows\\evil.nvjs",
            "nv.Command.Exit.Execute()",
        ),
    ]);
    seeds.either("names-that-leave-the-profile", layout(&leaving));
    let paths = [
        "\\\\?\\C:\\Manga\\Vol 01.zip",
        "C:\\..\\..\\Windows\\System32",
        "\\\\nas\\comics\\..\\..\\secret",
        "D:\\Books\\\u{0}hidden.zip",
        "D:\\Books\\\\\\\\double.cbz",
        "CON",
        "",
    ];
    let items: Vec<String> = paths
        .iter()
        .map(|path| {
            format!(
                "{{\"Path\": {}, \"LastAccessTime\": \"2026-08-14T22:31:07+09:00\", \"Page\": \"..\\\\..\\\\x.jpg\"}}",
                quoted(path)
            )
        })
        .collect();
    let history = format!(
        "{{\"Format\": \"NeeView.History/46.3.0\", \"Items\": [{}, {{\"Path\": \"D:\\\\{}.zip\"}}]}}",
        items.join(", "),
        "long".repeat(8_000)
    );
    seeds.either(
        "history-with-hostile-paths",
        layout(&[file("History.json", &history)]),
    );
    let surrogates =
        "{\"Format\": \"NeeView.History/46.3.0\", \"Items\": [{\"Path\": \"D:\\\\\\ud800.zip\"}]}";
    seeds.either(
        "lone-surrogate-escape",
        layout(&[file("History.json", surrogates)]),
    );
    let numbers = concat!(
        "{\"Format\": \"NeeView/46.3.0\", \"Config\": {\"Slider\": {\"Thickness\": 1e400},",
        " \"FilmStrip\": {\"ImageWidth\": -0}, \"Book\": {\"PageEndAction\": 18446744073709551616},",
        " \"View\": {\"AngleFrequency\": NaN}}}",
    );
    seeds.either(
        "numbers-out-of-range",
        layout(&[file("UserSetting.json", numbers)]),
    );
    let deep = format!(
        "{{\"Format\": \"NeeView/46.3.0\", \"Config\": {}}}",
        nested("{\"a\": ", "1", "}", 200).trim_end()
    );
    seeds.either(
        "user-setting-200-deep",
        layout(&[file("UserSetting.json", &deep)]),
    );
    let format = "{\"Format\": \"NeeView/99.0.0\", \"Config\": {}}";
    seeds.either(
        "from-a-future-version",
        layout(&[file("UserSetting.json", format)]),
    );
    let twice = [
        file(
            "History.json",
            "{\"Format\": \"NeeView.History/46.3.0\", \"Items\": []}",
        ),
        file("History.json", "not json"),
    ];
    seeds.either("one-file-twice", layout(&twice));
    let mut latin1 = layout(&[file(
        "Bookmark.json",
        "{\"Format\": \"NeeView.Bookmark/46.3.0\", \"Nodes\": \"",
    )]);
    latin1.truncate(latin1.len() - 1);
    latin1.extend(b"caf\xe9\"}\n");
    seeds.either("latin-1-bookmark", latin1);
    let items = "{\"Path\": \"D:\\\\Manga\\\\Vol 02.zip\\\\012.jpg\"}, ".repeat(1_200);
    let playlist = format!(
        "{{\"Format\": \"NeeView.Playlist/2.0.1\", \"Items\": [{}]}}",
        items.trim_end_matches(", ")
    );
    seeds.either(
        "playlist-of-1200-items",
        layout(&[file("Playlists\\Long.nvpls", &playlist)]),
    );
}
