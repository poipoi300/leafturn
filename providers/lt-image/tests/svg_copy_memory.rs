//! Documents whose `use` copies would outgrow the open credit are refused
//! before usvg builds them, as a counting allocator measures it: a pattern
//! shadowed by a copy that shares its id, `use` fan-outs within a pattern
//! nothing uses or one copied out of `metadata`, and the text nodes of
//! every copy of text, and the list of what `feImage` elements link to
//! that usvg gathers as it breaks recursive ones.

#[path = "../../../fixtures/large-stills/allocation.rs"]
mod allocation;

use std::sync::atomic::Ordering;

use allocation::{LIVE, PEAK};
use lt_format_api::{ByteSource, FormatProvider as _, Limit, ProviderError, ReadError};
use lt_image::{SvgFonts, SvgProvider};

struct Memory(Vec<u8>);

impl ByteSource for Memory {
    fn len(&self) -> Option<u64> {
        Some(self.0.len() as u64)
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> Result<usize, ReadError> {
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(self.0.len());
        let len = bytes.len().min(self.0.len() - start);
        bytes[..len].copy_from_slice(&self.0[start..start + len]);
        Ok(len)
    }
}

fn svg_of(body: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="10" height="10">{body}</svg>"#
    )
}

#[test]
fn copies_past_the_credit_are_refused_before_usvg_builds_them() {
    let shadowed = svg_of(&format!(
        r##"<defs><pattern id="p" width="1" height="1">{}</pattern></defs><metadata><g id="wrap"><pattern id="p"/></g></metadata><use href="#wrap"/>{}"##,
        r#"<rect width="1" height="1"/>"#.repeat(400),
        r#"<rect width="5" height="5" fill="url(#p)"/>"#.repeat(1200)
    ));
    let mut fanned = format!(
        r#"<pattern id="unused"><g id="l0"><rect width="1" height="1" style="font-family:{}"/></g>"#,
        "a".repeat(8192)
    );
    for (level, copies) in [10, 10, 10, 20].into_iter().enumerate() {
        fanned += &format!(
            r#"<g id="l{}">{}</g>"#,
            level + 1,
            format!(r##"<use href="#l{level}"/>"##).repeat(copies)
        );
    }
    fanned += "</pattern>";
    let copied_out = |wrap: (&str, &str)| svg_of(&format!("{}{fanned}{}", wrap.0, wrap.1));
    let text = |l0: &str, fans: &[usize]| {
        let mut body = format!(r#"<pattern id="unused"><g id="l0">{l0}</g>"#);
        for (level, &copies) in fans.iter().enumerate() {
            body += &format!(
                r#"<g id="l{}">{}</g>"#,
                level + 1,
                format!(r##"<use href="#l{level}"/>"##).repeat(copies)
            );
        }
        svg_of(&(body + "</pattern>"))
    };
    let long = format!("<text>{}</text>", "a".repeat(1 << 16));
    let split = format!("<text>{}</text>", "a<!-- -->".repeat(400));
    // 200 `feImage` elements linking to an element whose filter list
    // names their parent 20,000 times: usvg gathers 4,000,000 node ids.
    let gathered = svg_of(&format!(
        r##"<defs><g id="r" filter="{}"/></defs><g id="f">{}</g>"##,
        "url(#f) ".repeat(20_000),
        r##"<feImage href="#r"/>"##.repeat(200),
    ));
    // 30 copies of an element with 5,000 filter functions, each of which
    // usvg builds a filter for: 66.7 MB held against 17.3 MB.
    let functions = svg_of(&format!(
        r##"<defs><rect id="r" width="5" height="5" filter="{}"/></defs>{}"##,
        "invert(1) ".repeat(5_000),
        (0..30)
            .map(|at| format!(r##"<use href="#r" x="{at}"/>"##))
            .collect::<String>()
    ));
    // The same, with the parent copied by a `use` before it lies in
    // place; its id under another name in another namespace beside its
    // own, or in the SVG one; and the element linked to a span of text a
    // `use` copies, which keeps its id. Each held 50.6 MB of 18.1 MB.
    let feimages = r##"<feImage href="#r"/>"##.repeat(200);
    let list = "url(#f) ".repeat(20_000);
    let parented = |parent: &str| {
        svg_of(&format!(
            r##"<defs><g id="r" filter="{list}"/></defs>{parent}{feimages}</g>"##
        ))
    };
    // 120, as the copy converts them too.
    let copied_first = svg_of(&format!(
        r##"<defs><g id="r" filter="{list}"/></defs><use href="#f"/><g id="f">{}</g>"##,
        r##"<feImage href="#r"/>"##.repeat(120)
    ));
    let decoy = parented(r#"<g xmlns:x="urn:x" x:id="decoy" id="f">"#);
    let svg_named = parented(r#"<g xmlns:s="http://www.w3.org/2000/svg" s:id="f">"#);
    let span = svg_of(&format!(
        r##"<metadata><text id="t"><tspan id="r" filter="{list}">a</tspan></text></metadata><use href="#t"/><g id="f">{feimages}</g>"##
    ));
    let mut report = String::new();
    for (name, svg) in [
        ("a pattern shadowed by a copy", shadowed),
        ("fan-outs in an unused pattern", svg_of(&fanned)),
        (
            "fan-outs in a pattern copied out of metadata",
            copied_out(("<metadata>", r##"</metadata><use href="#unused"/>"##)),
        ),
        (
            "fan-outs in defs copied out of metadata",
            copied_out((
                r#"<metadata><defs id="d">"#,
                r##"</defs></metadata><use href="#d"/>"##,
            )),
        ),
        ("copies of a long text", text(&long, &[10, 10, 10, 4])),
        ("copies of split text", text(&split, &[10, 10, 10, 2])),
        ("what feImage elements link to, gathered", gathered),
        ("gathered, the parent copied first", copied_first),
        ("gathered, beside an id in another namespace", decoy),
        ("gathered, the parent's id in the SVG namespace", svg_named),
        ("gathered from a span a copy keeps", span),
    ] {
        let credit = SvgProvider::input_credit(svg.len() as u64);
        let source: Box<dyn ByteSource> = Box::new(Memory(svg.into_bytes()));
        let baseline = LIVE.load(Ordering::Relaxed);
        PEAK.store(baseline, Ordering::Relaxed);
        let opened = SvgProvider::default().open(source).map(|_| ());
        let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
        println!("{name}: {opened:?}, held {held} against a credit of {credit}");
        if opened != Err(ProviderError::LimitExceeded(Limit::Memory)) || held > credit {
            report.push_str(&format!("{name}: {opened:?}, held {held} of {credit}\n"));
        }
    }
    // Collecting that many filters takes as long as holding them is large:
    // either refuses it, before usvg builds any.
    let credit = SvgProvider::input_credit(functions.len() as u64);
    let source: Box<dyn ByteSource> = Box::new(Memory(functions.into_bytes()));
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let opened = SvgProvider::default().open(source).map(|_| ());
    let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    println!("filter functions in every copy: {opened:?}, held {held} against {credit}");
    if !matches!(opened, Err(ProviderError::LimitExceeded(_))) || held > credit {
        report.push_str(&format!(
            "filter functions: {opened:?}, held {held} of {credit}\n"
        ));
    }
    assert!(report.is_empty(), "{report}");
}

/// The characters usvg's text may draw are gathered for the fonts without
/// a list of every character of the document: 30 MB of `desc` had held
/// 210 MB against 128 MiB, and a 2 MB style sheet 42.3 MB against 32.8 MB.
#[test]
fn text_usvg_never_draws_is_never_listed() {
    let desc = svg_of(&format!("<desc>{}</desc>", "a".repeat(30 << 20)));
    let style = svg_of(&format!(
        "<style>/*{}*/</style><text>a</text>",
        "a".repeat(2 << 20)
    ));
    let mut report = String::new();
    for (name, svg, fonts) in [
        ("desc", desc.clone(), SvgFonts::None),
        ("desc with the system's fonts", desc, SvgFonts::System),
        ("style", style.clone(), SvgFonts::None),
        ("style with the system's fonts", style, SvgFonts::System),
    ] {
        let credit = SvgProvider::input_credit(svg.len() as u64);
        let source: Box<dyn ByteSource> = Box::new(Memory(svg.into_bytes()));
        let mut provider = SvgProvider::new(fonts);
        let baseline = LIVE.load(Ordering::Relaxed);
        PEAK.store(baseline, Ordering::Relaxed);
        let opened = provider.open(source).map(|_| ());
        let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
        println!("{name}: {opened:?}, held {held} against a credit of {credit}");
        if held > credit {
            report.push_str(&format!("{name}: {opened:?}, held {held} of {credit}\n"));
        }
    }
    assert!(report.is_empty(), "{report}");
}

/// usvg builds every filter of a list before the value it cannot parse,
/// then drops them: 100,000 filter functions before `bad()` held 43 MB at
/// once against 24.4 MB, and 30 copies took seconds.
#[test]
fn a_filter_list_that_fails_to_parse_is_priced_up_to_the_failure() {
    let svg = svg_of(&format!(
        r##"<defs><rect id="r" width="5" height="5" filter="{}bad()"/></defs>{}"##,
        "invert(1) ".repeat(100_000),
        r##"<use href="#r"/>"##.repeat(30)
    ));
    let credit = SvgProvider::input_credit(svg.len() as u64);
    let source: Box<dyn ByteSource> = Box::new(Memory(svg.into_bytes()));
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let opened = SvgProvider::default().open(source).map(|_| ());
    let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    println!("a failed list: {opened:?}, held {held} against a credit of {credit}");
    assert!(
        matches!(opened, Err(ProviderError::LimitExceeded(_))) && held <= credit,
        "{opened:?}, held {held} of {credit}"
    );
}

/// A short id is looked up without keeping an entry for each place it is
/// named: 3,000,000 names of one had grown the survey's table of links
/// past 128 MiB.
#[test]
fn every_name_of_a_short_id_keeps_nothing() {
    let svg = svg_of(&format!(
        r#"<rect width="5" height="5" filter="{}"/>"#,
        "url(#a)".repeat(3_000_000)
    ));
    let credit = SvgProvider::input_credit(svg.len() as u64);
    let source: Box<dyn ByteSource> = Box::new(Memory(svg.into_bytes()));
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let opened = SvgProvider::default().open(source).map(|_| ());
    let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    println!("short names: {opened:?}, held {held} against a credit of {credit}");
    assert!(held <= credit, "{opened:?}, held {held} of {credit}");
}

/// usvg clips every nested `svg` a `use` copies with a clip path of its
/// own, and collects them all: 110,000 copies of an empty one held 141.89
/// MiB of a 128 MiB credit and took 13.3 s; 55,000 opened, unpriced.
#[test]
fn the_clip_path_of_every_copied_viewport_is_priced() {
    // 110 viewports copied 500 times, past a comment giving the most
    // credit, so that what the copies build is all that can refuse them.
    let svg = svg_of(&format!(
        r##"<!--{}--><defs><g id="a">{}</g><g id="b">{}</g></defs><use href="#b"/>"##,
        "x".repeat(14 << 20),
        r#"<svg width="1" height="1"/>"#.repeat(110),
        r##"<use href="#a"/>"##.repeat(500)
    ));
    let credit = SvgProvider::input_credit(svg.len() as u64);
    let source: Box<dyn ByteSource> = Box::new(Memory(svg.into_bytes()));
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let opened = SvgProvider::default().open(source).map(|_| ());
    let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    println!("viewports: {opened:?}, held {held} against a credit of {credit}");
    assert!(
        matches!(opened, Err(ProviderError::LimitExceeded(_))) && held <= credit,
        "{opened:?}, held {held} of {credit}"
    );
}

/// 1,200 targets, each copying the one before, the first text of 5,000
/// named spans: listing every target's spans kept 6,000,000 before the
/// survey could refuse the copies.
#[test]
fn a_chain_of_copies_lists_its_spans_once() {
    let chain: String = (1..=1200)
        .map(|at| format!(r##"<g id="t{at}"><use href="#t{}"/></g>"##, at - 1))
        .collect();
    let spans: String = (0..5000)
        .map(|at| format!(r#"<tspan id="s{at}"/>"#))
        .collect();
    let svg = svg_of(&format!(
        r#"<metadata><text id="t0">{spans}</text></metadata><defs>{chain}</defs>"#
    ));
    let credit = SvgProvider::input_credit(svg.len() as u64);
    let source: Box<dyn ByteSource> = Box::new(Memory(svg.into_bytes()));
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let opened = SvgProvider::default().open(source).map(|_| ());
    let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    println!("a chain: {opened:?}, held {held} against a credit of {credit}");
    assert!(
        matches!(opened, Err(ProviderError::LimitExceeded(_))) && held <= credit,
        "{opened:?}, held {held} of {credit}"
    );
}

/// usvg skips a `use` when a `use` anywhere within what it names, within
/// `metadata` too, links back to that: the span such a `use` would copy
/// hid the pattern 1,200 rects paint, which held 148.27 MiB of 17.3 MB.
#[test]
fn a_use_usvg_skips_never_shadows_a_paint_server() {
    let svg = svg_of(&format!(
        r##"<defs><pattern id="p" width="1" height="1">{}</pattern></defs><pattern id="unused2"><metadata><g id="g"><text><tspan id="p"/></text><metadata><use href="#g"/></metadata></g></metadata></pattern><pattern id="unused"><use href="#g"/></pattern>{}"##,
        r#"<rect width="1" height="1"/>"#.repeat(400),
        r#"<rect width="5" height="5" fill="url(#p)"/>"#.repeat(1200)
    ));
    let credit = SvgProvider::input_credit(svg.len() as u64);
    let source: Box<dyn ByteSource> = Box::new(Memory(svg.into_bytes()));
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let opened = SvgProvider::default().open(source).map(|_| ());
    let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    println!("a skipped use: {opened:?}, held {held} against a credit of {credit}");
    assert!(
        matches!(opened, Err(ProviderError::LimitExceeded(_))) && held <= credit,
        "{opened:?}, held {held} of {credit}"
    );
}

/// A span of copied text inherits its filter list through the `use` that
/// copies it: 1,000 `feImage` elements linking to the span gathered their
/// group 20,000 times each, which held 192.38 MiB of 18.2 MB.
#[test]
fn a_copied_span_inherits_through_the_use_that_copies_it() {
    let svg = svg_of(&format!(
        r##"<metadata><text id="t" filter="inherit"><tspan id="r" filter="inherit">a</tspan></text></metadata><pattern id="unused"><use href="#t" filter="{}"/></pattern><g id="f">{}</g>"##,
        "url(#f) ".repeat(20_000),
        r##"<feImage href="#r"/>"##.repeat(1000)
    ));
    let credit = SvgProvider::input_credit(svg.len() as u64);
    let source: Box<dyn ByteSource> = Box::new(Memory(svg.into_bytes()));
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let opened = SvgProvider::default().open(source).map(|_| ());
    let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    println!("an inherited list: {opened:?}, held {held} against a credit of {credit}");
    assert!(
        matches!(opened, Err(ProviderError::LimitExceeded(_))) && held <= credit,
        "{opened:?}, held {held} of {credit}"
    );
}

/// What a span of copied text inherits is found by property: a fill read
/// first through the same copy had answered for the filter list, and
/// 1,000 `feImage` elements gathered their filter 20,000 times each, which
/// held 192.4 MiB.
#[test]
fn a_copied_span_inherits_each_property_apart() {
    let svg = svg_of(&format!(
        r##"<metadata><text id="t" filter="inherit"><tspan id="r" filter="inherit">a</tspan></text></metadata><pattern id="unused"><use href="#t" filter="{}"/></pattern><rect width="1" height="1" fill="url(#r)"/><defs><filter id="f">{}</filter></defs>"##,
        "url(#f) ".repeat(20_000),
        r##"<feImage href="#r"/>"##.repeat(1000)
    ));
    let credit = SvgProvider::input_credit(svg.len() as u64);
    let source: Box<dyn ByteSource> = Box::new(Memory(svg.into_bytes()));
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let opened = SvgProvider::default().open(source).map(|_| ());
    let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    println!("by property: {opened:?}, held {held} against a credit of {credit}");
    assert!(
        matches!(opened, Err(ProviderError::LimitExceeded(_))) && held <= credit,
        "{opened:?}, held {held} of {credit}"
    );
}

/// Opens `svg` with `fonts`, answering how it opened, what it held at most
/// and its credit.
fn opened_with(svg: String, fonts: SvgFonts) -> (Result<(), ProviderError>, u64, u64) {
    let credit = SvgProvider::input_credit(svg.len() as u64);
    let source: Box<dyn ByteSource> = Box::new(Memory(svg.into_bytes()));
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let opened = SvgProvider::new(fonts).open(source).map(|_| ());
    let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    (opened, held, credit)
}

/// Asserts `svg` is refused for a limit, holding no more than its credit.
fn refused_within_credit(label: &str, svg: String) {
    refused_within_credit_with(label, svg, SvgFonts::None);
}

/// Asserts `svg` opened with `fonts` is refused, as
/// [`refused_within_credit`].
fn refused_within_credit_with(label: &str, svg: String, fonts: SvgFonts) {
    let (opened, held, credit) = opened_with(svg, fonts);
    println!("{label}: {opened:?}, held {held} against a credit of {credit}");
    assert!(
        matches!(opened, Err(ProviderError::LimitExceeded(_))) && held <= credit,
        "{label}: {opened:?}, held {held} of {credit}"
    );
}

/// A comment that gives a document the most credit.
fn credit() -> String {
    format!("<!--{}-->", "x".repeat(14 << 20))
}

/// usvg reads `overflow` as cascaded, a rule over an attribute: 49,500
/// copied viewports, and markers on 50,000 paths, each `visible` by
/// attribute but hidden by a rule, opened unpriced.
#[test]
fn a_rule_hiding_overflow_clips_viewports_and_markers() {
    refused_within_credit(
        "viewports",
        svg_of(&format!(
            r##"{}<style>svg svg {{ overflow: hidden }}</style><defs><g id="a">{}</g><g id="b">{}</g></defs><use href="#b"/>"##,
            credit(),
            r#"<svg width="1" height="1" overflow="visible"/>"#.repeat(110),
            r##"<use href="#a"/>"##.repeat(450)
        )),
    );
    refused_within_credit(
        "markers",
        svg_of(&format!(
            r##"{}<style>marker {{ overflow: hidden }}</style><defs><marker id="m" overflow="visible"><rect width="1" height="1"/></marker></defs>{}"##,
            credit(),
            r##"<path d="M0 0 L1 1" marker-start="url(#m)"/>"##.repeat(50_000)
        )),
    );
}

/// usvg keeps the size a `use` gives an `svg` for every `svg` within, and
/// clips each: 75,000 copies of a nested one sized only that way opened
/// unpriced, holding 103.7 MB.
#[test]
fn a_use_sizes_every_svg_within_what_it_names() {
    refused_within_credit(
        "nested",
        svg_of(&format!(
            r##"{}<defs><svg id="s" width="1" height="1"><g>{}</g></svg></defs>{}"##,
            credit(),
            "<svg/>".repeat(150),
            r##"<use href="#s" width="1" height="1"/>"##.repeat(500)
        )),
    );
}

/// An `feImage` of an image whose aspect slices it gets a clip path of its
/// own each time its filter converts: 40,000 rects with one bounding-box
/// filter held 198.6 MB of a 128 MiB credit.
#[test]
fn every_sliced_filter_image_is_clipped() {
    const PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
    refused_within_credit(
        "sliced",
        svg_of(&format!(
            r##"{}<defs><filter id="f"><feImage href="{PNG}" preserveAspectRatio="xMidYMid slice"/></filter></defs>{}"##,
            credit(),
            r#"<rect width="5" height="5" filter="url(#f)"/>"#.repeat(40_000)
        )),
    );
}

/// usvg parses a primitive's number lists, and copies its result and input
/// names, each time a bounding-box filter converts: 200 rects with a table
/// of 250,000 values held 201.2 MiB, and 250 with a 500 KB result name
/// another primitive takes held 239.7 MiB.
#[test]
fn what_filter_primitives_copy_is_priced_per_conversion() {
    refused_within_credit(
        "table",
        svg_of(&format!(
            r##"<defs><filter id="f"><feComponentTransfer><feFuncR type="table" tableValues="{}"/></feComponentTransfer></filter></defs>{}"##,
            "0 ".repeat(250_000),
            r#"<rect width="5" height="5" filter="url(#f)"/>"#.repeat(200)
        )),
    );
    let name = "r".repeat(500_000);
    refused_within_credit(
        "names",
        svg_of(&format!(
            r##"<defs><filter id="f"><feFlood result="{name}"/><feOffset in="{name}"/></filter></defs>{}"##,
            r#"<rect width="5" height="5" filter="url(#f)"/>"#.repeat(250)
        )),
    );
}

/// usvg holds the filters each list that fails to parse built before the
/// failure while it converts what the list names next, through every
/// level: 80 levels, each building 35 copies of a filter, then naming one
/// whose image converts the next level, held 407.4 MiB of 16.4 MiB.
#[test]
fn lists_that_fail_to_parse_hold_their_filters_through_every_level() {
    let levels: String = (0..80)
        .map(|level| {
            let next = if level < 79 {
                format!(" url(#f{})", level + 1)
            } else {
                String::new()
            };
            format!(
                r##"<g id="g{level}" filter="{}{next} bad()"><rect width="1" height="1"/></g><filter id="f{level}"><feImage href="#g{level}"/></filter>"##,
                "url(#big) ".repeat(35)
            )
        })
        .collect();
    refused_within_credit(
        "levels",
        svg_of(&format!(
            r#"<defs><filter id="big">{}</filter></defs>{levels}"#,
            "<feFlood/>".repeat(100)
        )),
    );
}

/// Each shape a `use` copies that paints with `context-fill` gets its own
/// copy of the `use`'s paint, a pattern's content too: 1,200 rects with a
/// pattern of 400 held 148.5 MiB. Within a marker, the shapes of a `use`
/// paint with the marked shape's, each a copy of it: 300 at a few
/// vertices of a path filled with the pattern held 516.6 MiB.
#[test]
fn context_paint_through_a_use_is_copied_for_every_shape() {
    let pattern = format!(
        r#"<pattern id="p" width="1" height="1">{}</pattern>"#,
        r#"<rect width="1" height="1"/>"#.repeat(400)
    );
    refused_within_credit(
        "use",
        svg_of(&format!(
            r##"<defs>{pattern}<g id="g">{}</g></defs><use href="#g" fill="url(#p)"/>"##,
            r#"<rect width="1" height="1" fill="context-fill"/>"#.repeat(1200)
        )),
    );
    refused_within_credit(
        "marker",
        svg_of(&format!(
            r##"<defs>{pattern}<g id="many">{}</g><marker id="m"><use href="#many" fill="context-fill"/></marker></defs><path fill="url(#p)" marker-mid="url(#m)" d="M0 0{}"/>"##,
            r#"<rect width="1" height="1" fill="context-fill"/>"#.repeat(300),
            " L1 1".repeat(10)
        )),
    );
}

/// A filter without primitives takes its template's, each time it
/// converts: 200 rects with a filter whose template holds a table of
/// 250,000 values held 10.1 times the credit.
#[test]
fn a_filter_template_is_priced_per_conversion() {
    refused_within_credit(
        "template",
        svg_of(&format!(
            r##"<defs><filter id="t"><feComponentTransfer><feFuncR type="table" tableValues="{}"/></feComponentTransfer></filter><filter id="f" href="#t"/></defs>{}"##,
            "0 ".repeat(250_000),
            r#"<rect width="5" height="5" filter="url(#f)"/>"#.repeat(200)
        )),
    );
}

/// usvg keeps every filter a list names in its cache, a bounding-box one
/// under an id of its own each time, even when the list then fails to
/// parse: 2,000 elements naming a filter of 100 primitives so had their
/// filters priced as one.
#[test]
fn every_filter_a_failed_list_names_stays_cached() {
    refused_within_credit(
        "cached",
        svg_of(&format!(
            r##"<defs><filter id="big">{}</filter></defs>{}"##,
            "<feFlood/>".repeat(100),
            r#"<rect width="5" height="5" filter="url(#big) bad()"/>"#.repeat(2000)
        )),
    );
}

/// usvg keeps the paint a `use` converts for its own fill in its cache,
/// whatever it copies: a pattern of 200 rects with a filter whose table
/// holds 250,000 values, given to a `use` of an empty group, held 201.5
/// MiB.
#[test]
fn the_paint_a_use_converts_for_itself_stays_cached() {
    refused_within_credit(
        "use paint",
        svg_of(&format!(
            r##"<defs><filter id="f"><feComponentTransfer><feFuncR type="table" tableValues="{}"/></feComponentTransfer></filter><pattern id="p" width="1" height="1">{}</pattern><g id="empty"/></defs><use href="#empty" fill="url(#p)"/>"##,
            "0 ".repeat(250_000),
            r#"<rect width="1" height="1" filter="url(#f)"/>"#.repeat(200)
        )),
    );
}

/// Each `use` resolves its stroke, parsing the dash list again and holding
/// it while it converts its copy: 80 copies nested under a list of 50,000
/// values, the targets out of the way in `metadata`, held 21.4 MB against
/// a credit of 17.6 MB.
#[test]
fn a_use_holds_its_dash_list_while_its_copy_converts() {
    let chain: String = (1..80)
        .map(|at| format!(r##"<g id="u{at}"><use href="#u{}"/></g>"##, at - 1))
        .collect();
    refused_within_credit(
        "dashes",
        svg_of(&format!(
            r##"<metadata><g id="u0"/>{chain}</metadata><g stroke="red" stroke-dasharray="{}"><use href="#u79"/></g>"##,
            "1 ".repeat(50_000)
        )),
    );
}

/// usvg converts only the filter primitives it knows, and a merge takes an
/// input from every child it keeps, the previous result's when it names
/// none: 400 groups in a merge after a 500 KB result held 192.2 MiB, and so
/// did merge nodes after a stray one had hidden that result.
#[test]
fn every_child_of_a_merge_copies_the_previous_result() {
    let name = "r".repeat(500_000);
    refused_within_credit(
        "groups",
        svg_of(&format!(
            r#"<defs><filter id="f"><feFlood result="{name}"/><feMerge>{}</feMerge></filter></defs><rect width="5" height="5" filter="url(#f)"/>"#,
            "<g/>".repeat(400)
        )),
    );
    refused_within_credit(
        "nodes",
        svg_of(&format!(
            r#"<defs><filter id="f"><feFlood result="{name}"/><feMergeNode/><feMerge>{}</feMerge></filter></defs><rect width="5" height="5" filter="url(#f)"/>"#,
            "<feMergeNode/>".repeat(400)
        )),
    );
}

/// A pattern of 400 rects, `p`.
fn pattern() -> String {
    format!(
        r#"<pattern id="p" width="1" height="1">{}</pattern>"#,
        r#"<rect width="1" height="1"/>"#.repeat(400)
    )
}

/// 1,200 rects painting with `context-fill`.
fn context_rects() -> String {
    r#"<rect width="1" height="1" fill="context-fill"/>"#.repeat(1200)
}

/// usvg converts a mask, a pattern, and what an `feImage` names with the
/// state of what converts it, so `context-fill` within them paints with
/// the paint of the `use` or marked shape around: through a mask, a
/// filter's image and a pattern within a marker, 1,200 rects each held
/// 148.5 MiB.
#[test]
fn context_paint_reaches_into_resources() {
    let (pattern, rects) = (pattern(), context_rects());
    refused_within_credit(
        "mask",
        svg_of(&format!(
            r##"<defs>{pattern}<mask id="m">{rects}</mask><g id="g"><rect width="5" height="5" mask="url(#m)"/></g></defs><use href="#g" fill="url(#p)"/>"##
        )),
    );
    refused_within_credit(
        "image",
        svg_of(&format!(
            r##"<defs>{pattern}<filter id="f"><feImage href="#k"/></filter><g id="k">{rects}</g><g id="g"><rect width="5" height="5" filter="url(#f)"/></g></defs><use href="#g" fill="url(#p)"/>"##
        )),
    );
    refused_within_credit(
        "marker",
        svg_of(&format!(
            r##"<defs>{pattern}<pattern id="q" width="1" height="1">{rects}</pattern><marker id="m"><rect width="1" height="1" fill="url(#q)"/></marker></defs><path fill="url(#p)" marker-mid="url(#m)" d="M0 0 L1 1 L2 0"/>"##
        )),
    );
}

/// A shape within a marker painting with the marked shape's paint, and
/// marked in turn, hands that paint to its own markers' shapes: 300 in a
/// marker within a marker held 203.8 MiB.
#[test]
fn context_paint_passes_through_nested_markers() {
    let pattern = pattern();
    refused_within_credit(
        "nested",
        svg_of(&format!(
            r##"<defs>{pattern}<marker id="m2">{}</marker><marker id="m1"><path fill="context-fill" marker-mid="url(#m2)" d="M0 0 L1 1 L2 0"/></marker></defs><path fill="url(#p)" marker-mid="url(#m1)" d="M0 0 L1 1 L2 0"/>"##,
            r#"<rect width="1" height="1" fill="context-fill"/>"#.repeat(300)
        )),
    );
}

/// usvg keeps a text's paints in each span's chunk, laid-out span and
/// outline, and in each decoration's style and path: 500 glyphs placed one
/// by one, painting with a marked shape's paint, held 194.9 MB, and 100
/// placed glyphs filled and stroked with a pattern under three decorations
/// 32.1 MB, against credits of 16.9 and 16.8 MB.
#[test]
fn text_paints_are_copied_for_every_span_and_decoration() {
    let pattern = pattern();
    let placed = |count: usize| {
        (0..count)
            .map(|at| at.to_string())
            .collect::<Vec<_>>()
            .join(" ")
    };
    let positions = placed(500);
    refused_within_credit_with(
        "marked text",
        svg_of(&format!(
            r##"<defs>{pattern}<marker id="m"><text fill="context-fill" x="{positions}">{}</text></marker></defs><path fill="url(#p)" marker-mid="url(#m)" d="M0 0 L1 1 L2 0"/>"##,
            "a".repeat(500)
        )),
        SvgFonts::System,
    );
    refused_within_credit_with(
        "decorated text",
        svg_of(&format!(
            r##"<defs><pattern id="q" width="1" height="1">{}</pattern></defs><text fill="url(#q)" stroke="url(#q)" text-decoration="underline overline line-through" x="{}">{}</text>"##,
            r#"<rect width="1" height="1"/>"#.repeat(40),
            placed(100),
            "a".repeat(100)
        )),
        SvgFonts::System,
    );
}

/// `count` rects of one unit, each with `attributes`.
fn rects(count: usize, attributes: &str) -> String {
    format!(r#"<rect width="1" height="1" {attributes}/>"#).repeat(count)
}

/// A `use` converts its own fill with the state around it, so a pattern
/// it names, within a marker, paints `context-fill` with the marked
/// shape's pattern, which usvg caches with it: 1,200 rects copying one of
/// 400 through a `use` of an empty group held 155.7 MB against a credit of
/// 17.3 MB.
#[test]
fn a_use_converts_its_own_paint_for_the_paints_around_it() {
    refused_within_credit(
        "marker",
        svg_of(&format!(
            r##"<defs><pattern id="outer" width="1" height="1">{}</pattern><pattern id="inner" width="1" height="1">{}</pattern><g id="empty"/><marker id="m"><use href="#empty" fill="url(#inner)"/></marker></defs><path fill="url(#outer)" marker-mid="url(#m)" d="M0 0 L1 1 L2 0"/>"##,
            rects(400, ""),
            rects(1200, r#"fill="context-fill""#)
        )),
    );
}

/// usvg caches only a paint server it converts, so a pattern that comes
/// out empty is converted again for every `use` that names it, leaving
/// another copy of each bounding-box filter within in its cache: 300
/// `use` elements of a pattern whose masked group holds a filter of 400
/// primitives held 46.2 MB against a credit of 16.9 MB.
#[test]
fn a_paint_server_usvg_does_not_cache_is_converted_for_every_use() {
    refused_within_credit(
        "uncached",
        svg_of(&format!(
            r##"<defs><filter id="big">{}</filter><mask id="m"/><pattern id="p" width="1" height="1"><g mask="url(#m)"><rect width="1" height="1" filter="url(#big)"/></g></pattern><g id="e"/></defs>{}"##,
            "<feFlood/>".repeat(400),
            r##"<use href="#e" fill="url(#p)"/>"##.repeat(300)
        )),
    );
}

/// usvg caches a pattern with the paint `context-fill` took the first time
/// it converted it, within a `use`, and copies that with it wherever it is
/// used again: 50 rects outside painting with a pattern of 100 rects that
/// a `use` filled with another of 100 held 167.0 MB against a credit of
/// 16.9 MB.
#[test]
fn a_cached_paint_server_keeps_the_context_paint_it_was_converted_with() {
    refused_within_credit(
        "captured",
        svg_of(&format!(
            r##"<defs><pattern id="p1" patternUnits="userSpaceOnUse" width="1" height="1">{}</pattern><pattern id="p2" width="1" height="1">{}</pattern><g id="g"><rect width="1" height="1" fill="url(#p2)"/></g></defs><use href="#g" fill="url(#p1)"/>{}"##,
            rects(100, ""),
            rects(100, r#"fill="context-fill""#),
            rects(50, r##"fill="url(#p2)""##)
        )),
    );
}

/// usvg resolves `overflow: inherit` from the parent in its tree, a copy's
/// `use` included, keeping an `!important` value it copies over a later
/// declaration: 94 copies of 1,000 sized `svg` elements hidden through
/// their `use` held 139.2 MB against 128 MiB in 9.4 s, and markers on
/// 50,000 paths hidden by a rule over `defs` 151.4 MB.
#[test]
fn overflow_inherits_through_copies_and_important_values() {
    let pad = credit();
    refused_within_credit(
        "copies",
        svg_of(&format!(
            r##"{pad}<defs><g overflow="visible"><g id="t" overflow="inherit">{}</g></g></defs>{}"##,
            r#"<svg overflow="inherit" width="1" height="1"/>"#.repeat(1000),
            r##"<use href="#t" overflow="hidden"/>"##.repeat(94)
        )),
    );
    refused_within_credit(
        "important",
        svg_of(&format!(
            r##"{pad}<style>defs {{ overflow: hidden !important }} marker {{ overflow: inherit; overflow: visible }}</style><defs><marker id="m"><rect width="1" height="1"/></marker></defs>{}"##,
            r##"<path d="M0 0 L1 1" marker-end="url(#m)"/>"##.repeat(50_000)
        )),
    );
}

/// Every state usvg clones for what it converts holds a copy of the dash
/// list of the stroke `context-stroke` stands for: 100 nested `svg`
/// elements, each stroking nothing, copied by a `use` with a list of
/// 100,000 values held 41.1 MB against a credit of 18.4 MB.
#[test]
fn every_nested_state_holds_the_context_stroke_dash_list() {
    refused_within_credit(
        "nested",
        svg_of(&format!(
            r##"<defs><svg id="s0" stroke="none">{}{}</svg></defs><use stroke="black" stroke-dasharray="{}" href="#s0"/>"##,
            "<svg>".repeat(100),
            "</svg>".repeat(100),
            "1 ".repeat(100_000)
        )),
    );
}

#[test]
fn the_survey_holds_its_own_tables_within_the_credit() {
    // The survey's memo of each element's cascade, and of the values each
    // `inherit` takes, held 27.80 MiB for 15,000 empty groups against a
    // credit of 16.46 MiB, and 216 MiB for 100,000 elements inheriting
    // five properties beside a 14 MiB comment.
    let documents = [
        ("empty groups", svg_of(&"<g/>".repeat(15_000))),
        (
            "inherited properties",
            svg_of(&format!(
                "<!--{}-->{}",
                "x".repeat(14 << 20),
                r#"<rect fill="inherit" stroke="inherit" filter="inherit" clip-path="inherit" mask="inherit"/>"#
                    .repeat(100_000)
            )),
        ),
    ];
    let mut report = String::new();
    for (name, svg) in documents {
        let credit = SvgProvider::input_credit(svg.len() as u64);
        let source: Box<dyn ByteSource> = Box::new(Memory(svg.into_bytes()));
        let baseline = LIVE.load(Ordering::Relaxed);
        PEAK.store(baseline, Ordering::Relaxed);
        let opened = SvgProvider::default().open(source).map(|_| ());
        let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
        println!("{name}: {opened:?}, held {held} against a credit of {credit}");
        if held > credit {
            report.push_str(&format!("{name}: {opened:?}, held {held} of {credit}\n"));
        }
    }
    assert!(report.is_empty(), "{report}");
}

#[test]
fn a_tref_target_s_text_is_indexed_once_for_the_document() {
    // 950 nested groups around 10,000 text nodes, each named by a `tref`:
    // a list of the text nodes within each held 254 MB against a credit
    // of 17 MB.
    let mut body = String::from("<defs>");
    for level in 0..950 {
        body += &format!(r#"<g id="g{level}">"#);
    }
    body += &"a<g/>".repeat(10_000);
    body += &"</g>".repeat(950);
    body += "</defs><text>";
    for level in 0..950 {
        body += &format!(r##"<tref href="#g{level}"/>"##);
    }
    body += "</text>";
    let svg = svg_of(&body);
    let credit = SvgProvider::input_credit(svg.len() as u64);
    let source: Box<dyn ByteSource> = Box::new(Memory(svg.into_bytes()));
    let baseline = LIVE.load(Ordering::Relaxed);
    PEAK.store(baseline, Ordering::Relaxed);
    let opened = SvgProvider::default().open(source).map(|_| ());
    let held = (PEAK.load(Ordering::Relaxed) - baseline) as u64;
    assert!(held <= credit, "{opened:?}, held {held} of {credit}");
}
