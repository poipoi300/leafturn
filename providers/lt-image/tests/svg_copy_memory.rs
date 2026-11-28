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
