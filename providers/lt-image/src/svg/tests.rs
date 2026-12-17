use std::io::Cursor;
use std::sync::{Arc, Mutex};

use lt_format_api::{
    AlphaMode, ByteSource, DecodeRequest, DecodeTarget, FormatProvider, Frame, FrameBuf, Limit,
    MAX_PROBE_HEAD, MediaClass, OutputContract, PixelFormat, PlayCount, ProbeResult, ProviderError,
    ReadError, Region, Session,
};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::ImageKind;

use super::{
    BAND_BYTES, FIXED_BYTES, MAX_EDGE, MAX_SVG_BYTES, OPEN_BYTES, OPEN_FLOOR, SvgFonts,
    SvgProvider, bounded, ceil_pixels, embedded_image, entity_expansion, parse, prolog,
    root_is_svg, roxmltree,
};
use crate::tests::Bytes;

const RED: [u8; 4] = [255, 0, 0, 255];
const CLEAR: [u8; 4] = [0; 4];

fn open(svg: &str) -> Result<Box<dyn Session>, ProviderError> {
    SvgProvider::default().open(Box::new(Bytes(svg.as_bytes().to_vec())))
}

fn render(session: &mut dyn Session, target: DecodeTarget) -> Result<Frame, ProviderError> {
    let description = session.describe()?;
    let contract = OutputContract::for_request(&description, 0, target, 64 << 20)?;
    let mut sink = FrameBuf::new(contract);
    session.decode(&DecodeRequest { index: 0, target }, &mut sink)?;
    sink.finish()
}

fn pixel(frame: &Frame, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * frame.shape.width + x) * 4) as usize;
    frame.pixels[at..at + 4].try_into().unwrap()
}

/// A red left half, sharp at the centre line, with a viewBox.
const HALF: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="5" viewBox="0 0 100 50"><rect width="50" height="50" fill="#f00"/></svg>"##;

#[test]
fn svg_roots_are_recognised_after_any_prolog() {
    let mut provider = SvgProvider::default();
    assert_eq!(provider.info().id, SvgProvider::ID);
    assert_eq!(provider.info().media, [MediaClass::Still]);
    assert_eq!(provider.info().extensions, ["svg"]);
    let claimed = |provider: &mut SvgProvider, head: &str| {
        provider.probe(head.as_bytes(), None).unwrap() != ProbeResult::NOT_MINE
    };
    for head in [
        HALF,
        "\u{feff}  <?xml version=\"1.0\"?>\n<!-- a > comment -->\n<svg>",
        "<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"x>y\" [<!ENTITY a \"]>\">]><svg/>",
        "<!DOCTYPE svg [<!-- don't ]> --><?pi it's ]>?><!ELEMENT svg ANY> ] ><svg/>",
        "<svg:svg xmlns:svg=\"http://www.w3.org/2000/svg\">",
    ] {
        assert!(claimed(&mut provider, head), "{head}");
    }
    for head in [
        "<html><svg>",
        "plain text",
        "<?xml version=\"1.0\"?>",
        "<!-- unterminated",
        "<!DOCTYPE svg [",
        "<!DOCTYPE svg [<!-- ]><svg> -->",
        "<!DOCTYPE svg [%entities;]><svg/>",
        "<!DOCTYPE svg [<!ATTLIST svg a CDATA \"x>y\">]><svg/>",
        "<svg",
        "<?xml",
    ] {
        assert!(!claimed(&mut provider, head), "{head}");
    }
}

#[test]
fn a_prolog_longer_than_the_head_is_claimed_by_a_svg_name_and_checked_at_open() {
    let mut provider = SvgProvider::default();
    let comment = format!(
        "<?xml version=\"1.0\"?>\n<!-- {} -->\n",
        "c".repeat(MAX_PROBE_HEAD)
    );
    let document = format!("{comment}{HALF}");
    let head = &document.as_bytes()[..MAX_PROBE_HEAD];
    let score =
        |provider: &mut SvgProvider, head: &[u8], name| provider.probe(head, name).unwrap().score;
    assert_eq!(score(&mut provider, head, None), 0);
    assert_eq!(score(&mut provider, head, Some("book/cover.xml")), 0);
    let hinted = score(&mut provider, head, Some("book/Cover.SVG"));
    assert!(hinted > 0 && hinted < score(&mut provider, HALF.as_bytes(), None));
    assert_eq!(score(&mut provider, head, Some("book.svg/cover")), 0);
    let mut session = provider
        .open(Box::new(Bytes(document.into_bytes())))
        .unwrap();
    assert_eq!(session.describe().unwrap().width, 10);
    // A head that ends in the root's name, or in whitespace, may too.
    let padded = format!("{}<sv", " ".repeat(MAX_PROBE_HEAD - 3));
    assert!(score(&mut provider, padded.as_bytes(), Some("a.svg")) > 0);
    let blank = " ".repeat(MAX_PROBE_HEAD);
    assert!(score(&mut provider, blank.as_bytes(), Some("a.svg")) > 0);
    // A whole head is the whole story: a complete prolog before another
    // root, or text that is no prolog, and a short head that ends early.
    let html = format!("{}<html>", " ".repeat(MAX_PROBE_HEAD));
    assert_eq!(score(&mut provider, html.as_bytes(), Some("a.svg")), 0);
    let text = "t".repeat(MAX_PROBE_HEAD);
    assert_eq!(score(&mut provider, text.as_bytes(), Some("a.svg")), 0);
    let commented = format!("<!-- c -->{}", "t".repeat(MAX_PROBE_HEAD));
    assert_eq!(score(&mut provider, commented.as_bytes(), Some("a.svg")), 0);
    assert_eq!(score(&mut provider, b"<!-- cut", Some("a.svg")), 0);
    // The root decides at open.
    let other = format!("{comment}<html/>");
    assert!(matches!(
        provider.open(Box::new(Bytes(other.into_bytes()))),
        Err(ProviderError::Unsupported)
    ));
}

#[test]
fn the_prolog_ends_where_roxmltree_starts_the_root() {
    for text in [
        "<!DOCTYPE svg [<!-- ]><svg> -->]><svg/>",
        "<!DOCTYPE svg [<?pi ]><svg>?>]><svg/>",
        "<!DOCTYPE svg [<!ENTITY a \"]><svg>\"><!ENTITY b '\"]>'>]><svg/>",
        "<!DOCTYPE svg PUBLIC \"-//x//]>\" '[<svg>' [ ]><svg/>",
        "<!DOCTYPE svg SYSTEM \"x>y\">  <!-- c --> <?p q?> <svg/>",
        "<!DOCTYPE svg [<!ELEMENT svg ANY><!ATTLIST svg a CDATA #IMPLIED><!NOTATION n SYSTEM \"u\">]><svg/>",
        "<!DOCTYPE svg [<!ENTITY % p \"x\"><!ENTITY e SYSTEM \"u\" NDATA n>]><svg/>",
        "<!DOCTYPE svg [ <!-- don't --> ] ><svg/>",
    ] {
        let document = roxmltree::Document::parse_with_options(
            text,
            roxmltree::ParsingOptions {
                allow_dtd: true,
                ..roxmltree::ParsingOptions::default()
            },
        )
        .unwrap();
        let root = prolog(text.as_bytes()).unwrap().root;
        assert_eq!(
            text.len() - root.len(),
            document.root_element().range().start,
            "{text}"
        );
    }
}

#[test]
fn every_scale_renders_from_the_vectors_with_a_sharp_edge() {
    let mut session = open(HALF).unwrap();
    let description = session.describe().unwrap();
    assert_eq!((description.width, description.height), (10, 5));
    assert!(description.vector);
    assert!(description.modes.full && description.modes.scaled && !description.modes.region);
    assert_eq!(
        (description.format, description.alpha),
        (PixelFormat::Rgba8, AlphaMode::Straight)
    );
    assert_eq!(description.plays, PlayCount::ONCE);
    assert!(description.frames.is_empty());
    // The full render holds its band twice, drawn and written, and the
    // scratch of drawing the rect.
    assert_eq!(
        Some(description.peak_working_set),
        session.working_set(DecodeTarget::Full)
    );
    assert!((10 * 5 * 4 * 2..BAND_BYTES + FIXED_BYTES).contains(&description.peak_working_set));
    assert_eq!(
        session.working_set(DecodeTarget::Scaled(MAX_EDGE * 2)),
        None
    );
    for target in [
        DecodeTarget::Full,
        DecodeTarget::Scaled(40),
        DecodeTarget::Scaled(640),
        DecodeTarget::Scaled(4),
    ] {
        let frame = render(&mut *session, target).unwrap();
        let (width, height) = (frame.shape.width, frame.shape.height);
        assert_eq!(width, 2 * height, "{target:?} keeps the aspect ratio");
        // Above the native size too, the boundary columns are fully red and
        // fully clear: a rendered edge, not an interpolated one.
        assert_eq!(pixel(&frame, width / 2 - 1, height / 2), RED, "{target:?}");
        assert_eq!(pixel(&frame, width / 2, height / 2), CLEAR, "{target:?}");
    }
    assert_eq!(
        render(&mut *session, DecodeTarget::Scaled(640))
            .unwrap()
            .shape
            .width,
        640
    );
}

#[test]
fn intrinsic_sizes_round_up_and_huge_ones_are_bounded() {
    let size = |svg: &str| {
        let description = open(svg).unwrap().describe().unwrap();
        (description.width, description.height)
    };
    let svg =
        |attributes: &str| format!(r#"<svg xmlns="http://www.w3.org/2000/svg" {attributes}/>"#);
    assert_eq!(size(&svg(r#"width="10.2" height="3""#)), (11, 3));
    assert_eq!(
        size(&svg(r#"viewBox="0 0 30 20""#)),
        (30, 20),
        "the viewBox alone sizes it"
    );
    let (width, height) = size(&svg(r#"width="100000000" height="50000000""#));
    assert_eq!((width, height), (5792, 2896));
    assert!(u64::from(width) * u64::from(height) * 4 <= 64 << 20);
    assert_eq!(size(&svg(r#"width="100000" height="1""#)), (MAX_EDGE, 1));
    assert_eq!(bounded(4096, 4096), (4096, 4096));
    assert_eq!(bounded(40_000, 30_000), (4729, 3547));
    assert_eq!(bounded(1, u32::MAX), (1, MAX_EDGE));
    assert_eq!(ceil_pixels(0.1), 1);
    assert_eq!(ceil_pixels(f32::INFINITY), u32::MAX);
    let mut session = open(HALF).unwrap();
    assert_eq!(
        render(&mut *session, DecodeTarget::Scaled(20_000)).map(drop),
        Err(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
    let request = |target| DecodeRequest { index: 0, target };
    let mut sink = FrameBuf::new(
        OutputContract::for_request(&session.describe().unwrap(), 0, DecodeTarget::Full, 1 << 20)
            .unwrap(),
    );
    let edge = DecodeTarget::Scaled(MAX_EDGE * 2);
    assert_eq!(
        session.decode(&request(edge), &mut sink),
        Err(ProviderError::LimitExceeded(Limit::OutputBytes))
    );
    let region = DecodeTarget::Region(Region {
        x: 0,
        y: 0,
        width: 1,
        height: 1,
    });
    assert_eq!(
        session.decode(&request(region), &mut sink),
        Err(ProviderError::Unsupported)
    );
    let second = DecodeRequest {
        index: 1,
        target: DecodeTarget::Full,
    };
    assert_eq!(
        session.decode(&second, &mut sink),
        Err(ProviderError::Unsupported)
    );
}

/// What one pass of resvg draws, straight.
fn one_pass(svg: &str, width: u32, height: u32) -> Vec<u8> {
    let tree = parse(svg, || SvgFonts::None.database()).unwrap();
    let mut whole = Pixmap::new(width, height).unwrap();
    resvg::render(&tree, Transform::identity(), &mut whole.as_mut());
    whole
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let color = pixel.demultiply();
            [color.red(), color.green(), color.blue(), color.alpha()]
        })
        .collect()
}

#[test]
fn bands_render_the_same_pixels_as_one_pass() {
    // Two bands of 1024 rows and one of 52: each row is drawn and written.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="4096" height="2100">
        <defs><linearGradient id="g" x2="0" y2="1"><stop offset="0" stop-color="#08f"/><stop offset="1" stop-color="#f80" stop-opacity="0.5"/></linearGradient></defs>
        <rect width="4096" height="2100" fill="url(#g)"/>
        <circle cx="2048" cy="1024" r="900" fill="#0a0" fill-opacity="0.75"/>
        <path d="M0 1023.5 L4096 1024.5" stroke="#000" stroke-width="3"/>
    </svg>"##;
    let mut session = open(svg).unwrap();
    let working_set = session.working_set(DecodeTarget::Full).unwrap();
    assert_eq!(working_set / (4096 * 4 * 2), 1024);
    let frame = render(&mut *session, DecodeTarget::Full).unwrap();
    assert!(
        frame.pixels == one_pass(svg, 4096, 2100),
        "banded output differs from one pass"
    );
    // Translucent groups draw through layers as large as their boxes, cut
    // to five bands; these fit beside one band of all 1000 rows.
    let layered = r##"<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="1000">
        <g opacity="0.5"><rect x="-500" y="-500" width="2200" height="2000" fill="#36c"/>
        <circle cx="600" cy="500" r="450" fill="#c30"/></g>
        <g opacity="0.25"><path d="M0 0 L1200 1000" stroke="#000" stroke-width="9"/></g></svg>"##;
    assert_eq!(verdict(layered, DecodeTarget::Full), Ok(1000));
    let mut session = open(layered).unwrap();
    let frame = render(&mut *session, DecodeTarget::Full).unwrap();
    assert!(
        frame.pixels == one_pass(layered, 1200, 1000),
        "layered bands differ from one pass"
    );
}

/// The rows a band takes to render `svg` at `target`, or why it is
/// refused, as decoding meets it before drawing anything.
fn verdict(svg: &str, target: DecodeTarget) -> Result<u32, ProviderError> {
    priced(svg, target).map(|(_, rows)| rows)
}

/// The nanoseconds rendering `svg` at `target` is priced at, however long,
/// and the rows of its bands; refused only when its bands cannot fit.
fn priced(svg: &str, target: DecodeTarget) -> Result<(u64, u32), ProviderError> {
    let tree = super::deep(false, || parse(svg, || SvgFonts::None.database()))?;
    let (width, height) = super::intrinsic(&tree);
    let size = match target {
        DecodeTarget::Scaled(edge) => lt_format_api::vector_size(width, height, edge),
        _ => (width, height),
    };
    let rows = super::deep(false, || {
        super::Render::plan(&tree, size).map(|render| render.rows)
    });
    if !matches!(rows, Err(ProviderError::LimitExceeded(Limit::Deadline))) {
        let rows = rows?;
        let nanos = super::deep(false, || {
            let transform = super::scale(&tree, size);
            let mut plan = super::plan::plan(tree.root(), transform, size.0)?;
            let bands = super::plan::Bands {
                width: size.0,
                rows,
                count: size.1.div_ceil(rows),
            };
            plan.time(tree.root(), transform, bands, u64::MAX)
        })?;
        return Ok((nanos, rows));
    }
    Err(ProviderError::LimitExceeded(Limit::Deadline))
}

const DEADLINE: Result<u32, ProviderError> = Err(ProviderError::LimitExceeded(Limit::Deadline));

#[test]
fn layers_and_translucent_pixels_are_priced_past_the_deadline() {
    // A thousand translucent groups over the whole target: each a layer
    // allocated, cleared and composited, 16 s on one band.
    let layers = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="2048" height="2048">{}</svg>"#,
        r#"<g opacity=".5"><rect width="2048" height="2048"/></g>"#.repeat(1000)
    );
    assert_eq!(verdict(&layers, DecodeTarget::Full), DEADLINE);
    let mut session = open(&layers).unwrap();
    assert_eq!(
        render(&mut *session, DecodeTarget::Full).map(drop),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
    // A thousand translucent rectangles over it took 5.2 s: priced above
    // that, within the budget.
    let fills = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="2048" height="2048">{}</svg>"#,
        r#"<rect width="2048" height="2048" fill-opacity=".5"/>"#.repeat(1000)
    );
    let (nanos, rows) = priced(&fills, DecodeTarget::Full).unwrap();
    assert_eq!(rows, 2048);
    assert!(nanos >= 5_200_000_000, "{nanos}");
}

#[test]
fn embedded_rasters_are_priced_for_every_use_that_decodes_them() {
    // resvg decodes an embedded raster again for every use of it in every
    // band: a thousand uses of a 1,024 pixel square PNG under 40 nested
    // translucent groups took hours. Padding earns the document the open
    // credit its raster needs.
    let data = base64(&png(1024, 1024, RED));
    let padding = format!(
        "<!--{}-->",
        "x".repeat(usize::try_from(MAX_SVG_BYTES / 4).unwrap())
    );
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="64" height="64">{padding}<defs><image id="i" width="64" height="64" xlink:href="data:image/png;base64,{data}"/></defs>{}{}{}</svg>"##,
        r#"<g opacity=".99">"#.repeat(40),
        r##"<use xlink:href="#i"/>"##.repeat(1000),
        "</g>".repeat(40)
    );
    assert_eq!(verdict(&svg, DecodeTarget::Full), DEADLINE);
    // One use decodes once a band.
    let once = svg.replace(
        &r##"<use xlink:href="#i"/>"##.repeat(1000),
        r##"<use xlink:href="#i"/>"##,
    );
    let (nanos, _) = priced(&once, DecodeTarget::Full).unwrap();
    assert!(nanos >= 1024 * 1024 * 4, "{nanos}");
}

#[test]
fn merges_are_priced_for_each_input() {
    // An `feMerge` copies and draws each input over the region: a thousand
    // took 22 s at 1,024 pixels square.
    let merge = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024"><filter id="m" filterUnits="userSpaceOnUse" x="0" y="0" width="1024" height="1024"><feMerge>{}</feMerge></filter><rect width="1024" height="1024" filter="url(#m)"/></svg>"#,
        r#"<feMergeNode in="SourceGraphic"/>"#.repeat(1000)
    );
    assert_eq!(verdict(&merge, DecodeTarget::Full), DEADLINE);
}

#[test]
fn small_blurs_are_priced_as_the_iir_filter_resvg_runs() {
    // A deviation below 2 runs as an IIR filter at about 450 ns a pixel:
    // sixteen chained took 6 s at 1,024 pixels square.
    let chain = |blurs: usize| r#"<feGaussianBlur stdDeviation="1"/>"#.repeat(blurs);
    let one = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024"><filter id="b" filterUnits="userSpaceOnUse" x="0" y="0" width="1024" height="1024">{}</filter><rect width="1024" height="1024" fill="red" filter="url(#b)"/></svg>"#,
        chain(16)
    );
    let (nanos, _) = priced(&one, DecodeTarget::Full).unwrap();
    assert!(nanos >= 6_000_000_000, "{nanos}");
    // Four squares of five down a tall page are blurred again by every band
    // whose window reaches them: 15 s in the two bands they get, priced at
    // 32 s. The old plan priced a blur at 64 ns a pixel and drew them in
    // fourteen bands.
    let groups: String = (0..4)
        .map(|group| {
            let top = group * 1024;
            format!(
                r#"<filter id="b{group}" filterUnits="userSpaceOnUse" x="0" y="{top}" width="1024" height="1024">{}</filter><rect y="{top}" width="1024" height="1024" fill="red" filter="url(#b{group})"/>"#,
                chain(5)
            )
        })
        .collect();
    let tall = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="4096">{groups}</svg>"#
    );
    assert_eq!(verdict(&tall, DecodeTarget::Full), DEADLINE);
}

/// Three filters resvg 0.46 panics on when their layer is cut, each over a
/// region of rows 700 to 900, behind a translucent group too large for one
/// band: bands of 584 rows, whose windows never cut the filters.
const FILTERS: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="2048" height="2400">
    <filter id="light" filterUnits="userSpaceOnUse" x="100" y="700" width="400" height="200"><feDiffuseLighting surfaceScale="8" lighting-color="#fd8"><fePointLight x="300" y="760" z="60"/></feDiffuseLighting></filter>
    <filter id="shift" filterUnits="userSpaceOnUse" x="700" y="700" width="400" height="200"><feTurbulence baseFrequency="0.05" numOctaves="2" result="noise"/><feDisplacementMap in="SourceGraphic" in2="noise" scale="30" xChannelSelector="R" yChannelSelector="G"/></filter>
    <filter id="sum" filterUnits="userSpaceOnUse" x="1300" y="700" width="400" height="200"><feFlood flood-color="#0c6" flood-opacity="0.6" result="flood"/><feComposite in="SourceGraphic" in2="flood" operator="arithmetic" k1="0.5" k2="0.5" k3="0.4" k4="0.1"/></filter>
    <g opacity="0.5"><rect y="-2400" width="2048" height="7200" fill="#36c"/></g>
    <g filter="url(#light)"><circle cx="300" cy="800" r="90" fill="#fff"/></g>
    <g filter="url(#shift)"><rect x="760" y="730" width="280" height="140" fill="#c30"/></g>
    <g filter="url(#sum)"><circle cx="1500" cy="800" r="90" fill="#93f"/></g>
</svg>"##;

#[test]
fn filters_that_need_their_whole_region_render_in_bands_as_in_one_pass() {
    // On a cut layer these primitives assert their inputs' sizes and the
    // render panics; the bands are chosen so that no window cuts them.
    assert_eq!(verdict(FILTERS, DecodeTarget::Full), Ok(584));
    let mut session = open(FILTERS).unwrap();
    let frame = render(&mut *session, DecodeTarget::Full).unwrap();
    assert!(
        frame.pixels == one_pass(FILTERS, 2048, 2400),
        "banded filters differ from one pass"
    );
    // A region taller than bands within the band's budget hold uncut
    // takes bands half its height, beside what the render leaves of the
    // fixed budget. The band showing the region's bottom draws its layer
    // from above the band, an offset tiny-skia 0.11 rounds a row low: the
    // row below the region repeats its last, as one pass shows for a
    // region starting above the target.
    let tall = FILTERS.replace(
        r#"x="100" y="700" width="400" height="200""#,
        r#"x="100" y="100" width="400" height="2000""#,
    );
    assert_eq!(verdict(&tall, DecodeTarget::Full), Ok(1001));
    let mut session = open(&tall).unwrap();
    let frame = render(&mut *session, DecodeTarget::Full).unwrap();
    let mut expected = one_pass(&tall, 2048, 2400);
    let region = |row: usize| (row * 2048 + 100) * 4..(row * 2048 + 500) * 4;
    expected.copy_within(region(2099), region(2100).start);
    assert!(
        frame.pixels == expected,
        "banded tall filters differ from one pass"
    );
}

#[test]
fn nested_layers_keep_their_content_in_bands() {
    // A layer two layers deep is fitted to a window from its parent's cut
    // origin; cut twice, its content fell outside the band. Bands as tall
    // as a third of the target hold every window: two bands here.
    let nested = r##"<svg xmlns="http://www.w3.org/2000/svg" width="256" height="8000">
        <g opacity="0.9"><g opacity="0.9"><g opacity="0.9">
        <rect width="256" height="8000" fill="#36c"/>
        <circle cx="128" cy="7000" r="100" fill="#c30"/>
        <circle cx="128" cy="300" r="100" fill="#0a0"/>
        </g></g></g></svg>"##;
    let rows = verdict(nested, DecodeTarget::Full).unwrap();
    assert!((2667..8000).contains(&rows), "{rows}");
    let mut session = open(nested).unwrap();
    let frame = render(&mut *session, DecodeTarget::Full).unwrap();
    assert!(
        frame.pixels == one_pass(nested, 256, 8000),
        "nested layers differ from one pass"
    );
}

#[test]
fn bands_too_tall_for_their_budget_draw_on_the_fixed_budget() {
    // Three nested translucent layers over a 2,048 pixel square hold
    // 48 MiB uncut, more than the band's budget, and their windows need
    // bands a third as tall as the layers and a row either side; such
    // bands fit beside what the render leaves of the fixed budget.
    let square = |edge: u32| {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{edge}" height="{edge}">
            <g opacity="0.9"><g opacity="0.9"><g opacity="0.9">
            <rect width="{edge}" height="{edge}" fill="#36c"/>
            <circle cx="{middle}" cy="{middle}" r="100" fill="#c30"/>
            </g></g></g></svg>"##,
            middle = edge / 2
        )
    };
    let nested = square(2048);
    assert_eq!(
        verdict(&nested, DecodeTarget::Full),
        Ok((2048 + 5_u32).div_ceil(3))
    );
    let mut session = open(&nested).unwrap();
    let held = session.describe().unwrap().peak_working_set;
    assert!(
        (BAND_BYTES..BAND_BYTES + FIXED_BYTES).contains(&held),
        "{held}"
    );
    let frame = render(&mut *session, DecodeTarget::Full).unwrap();
    assert!(
        frame.pixels == one_pass(&nested, 2048, 2048),
        "nested layers differ from one pass"
    );
    // Twice as wide and as tall, its layers outgrow both budgets.
    assert_eq!(
        verdict(&square(4096), DecodeTarget::Full),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
}

#[test]
fn plots_and_dashed_grids_render_within_the_budget() {
    // A waveform of 20,000 points two pixels wide crosses each row 10,000
    // times; its sides are parallel, so it is priced at seconds, not the
    // minutes every pair of its edges would cost.
    let points: String = (0..20_000)
        .map(|step| {
            format!(
                " L{:.2} {}",
                10.0 + f64::from(step) * 0.1,
                if step % 2 == 0 { 710 } else { 1290 }
            )
        })
        .collect();
    let wave = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="2048" height="2048"><path d="M10 1000{points}" fill="none" stroke="navy" stroke-width="2"/></svg>"#
    );
    assert_eq!(verdict(&wave, DecodeTarget::Full), Ok(2048));
    let lines: String = (0..100)
        .map(|line| {
            let at = (f64::from(line) + 0.5) * 20.48;
            format!(r#"<path d="M{at:.2} 0V2048M0 {at:.2}H2048"/>"#)
        })
        .collect();
    let grid = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="2048" height="2048"><g stroke="#333" stroke-width="2" stroke-dasharray="4 4" fill="none">{lines}</g></svg>"##
    );
    assert_eq!(verdict(&grid, DecodeTarget::Full), Ok(2048));
    // Hairlines draw without edges at all.
    let hairlines = grid.replace(r#"stroke-width="2""#, r#"stroke-width="1""#);
    assert!(
        priced(&hairlines, DecodeTarget::Full).unwrap().0
            < priced(&grid, DecodeTarget::Full).unwrap().0
    );
}

fn png(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbaImage::from_pixel(width, height, image::Rgba(color))
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
        .unwrap();
    bytes
}

pub(super) fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for group in bytes.chunks(3) {
        let value = group.iter().enumerate().fold(0u32, |sum, (i, &byte)| {
            sum | u32::from(byte) << (16 - 8 * i)
        });
        for i in 0..4 {
            out.push(if i <= group.len() {
                DIGITS[(value >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

fn image_svg(href: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="4" height="4"><image width="4" height="4" xlink:href="{href}"/></svg>"#
    )
}

#[test]
fn only_bounded_embedded_rasters_load_and_nothing_is_fetched() {
    let directory = tempfile_dir();
    let file = directory.join("page.png");
    std::fs::write(&file, png(4, 4, RED)).unwrap();
    let path = file.to_str().unwrap();
    let nested = format!("data:image/svg+xml;base64,{}", base64(HALF.as_bytes()));
    for href in [
        path.to_owned(),
        format!("file://{path}"),
        "page.png".into(),
        "https://example.invalid/page.png".into(),
        nested,
    ] {
        let mut session = open(&image_svg(&href)).unwrap();
        let frame = render(&mut *session, DecodeTarget::Full).unwrap();
        assert!(
            frame.pixels.iter().all(|&byte| byte == 0),
            "{href} was loaded"
        );
    }
    let inline = format!("data:image/png;base64,{}", base64(&png(4, 4, RED)));
    let frame = render(&mut *open(&image_svg(&inline)).unwrap(), DecodeTarget::Full).unwrap();
    assert_eq!(pixel(&frame, 1, 1), RED);
    // A tiny PNG whose header claims a raster past the limits is dropped.
    let mut bomb = png(1, 1, RED);
    bomb[16..24].copy_from_slice(&[0, 0, 0x75, 0x30, 0, 0, 0x75, 0x30]);
    let bomb = format!("data:image/png;base64,{}", base64(&bomb));
    let frame = render(&mut *open(&image_svg(&bomb)).unwrap(), DecodeTarget::Full).unwrap();
    assert!(frame.pixels.iter().all(|&byte| byte == 0));
    let text = format!("data:text/plain;base64,{}", base64(b"not an image"));
    assert!(render(&mut *open(&image_svg(&text)).unwrap(), DecodeTarget::Full).is_ok());
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn embedded_rasters_are_sized_as_their_decoders_take_them() {
    use crate::animated::fixtures::{self, Frame, LOSSY};
    let kept = |bytes: Vec<u8>| embedded_image(Arc::new(bytes), &Mutex::default());
    let raster = |kind: &ImageKind| {
        let raster = super::plan::raster(kind).unwrap();
        (raster.size, raster.bytes)
    };
    // A GIF decodes its first frame at that frame's size, whatever its
    // screen's.
    let frames = [
        Frame::solid(0, 0, 64, 64, RED, 0),
        Frame::solid(0, 0, 1, 1, RED, 0),
    ];
    let mut gif = fixtures::gif(1, 1, &frames, None);
    assert_eq!(
        raster(&kept(gif.clone()).unwrap()),
        ((64, 64), 64 * 64 * 4 * 3 + super::plan::GIF_DECODER_BYTES)
    );
    let descriptor = gif
        .windows(9)
        .position(|bytes| bytes == [0x2c, 0, 0, 0, 0, 64, 0, 64, 0])
        .unwrap();
    gif[descriptor + 5..descriptor + 9].copy_from_slice(&[0x80, 0x3e, 0x80, 0x3e]);
    assert!(kept(gif).is_none(), "a 16,000 pixel square first frame");
    // A lossy WebP decodes its keyframe at the keyframe's own size, through
    // planes and copies of its partitions.
    let still = |keyframe: &[u8]| {
        let mut body = b"WEBP".to_vec();
        body.extend(fixtures::chunk(b"VP8X", &[0x10, 0, 0, 0, 2, 0, 0, 1, 0, 0]));
        body.extend(fixtures::chunk(b"ALPH", &[0, 255, 255, 255, 255, 255, 255]));
        body.extend_from_slice(keyframe);
        fixtures::chunk(b"RIFF", &body)
    };
    let keyframe = crate::Keyframe {
        size: (3, 2),
        len: 24,
        unbacked: 0,
    };
    assert_eq!(
        raster(&kept(still(LOSSY)).unwrap()),
        (
            (3, 2),
            3 * 2 * 4 * 5 + keyframe.decoding_bytes() + super::plan::WEBP_DECODER_BYTES
        )
    );
    assert_eq!(
        super::plan::raster(&kept(still(LOSSY)).unwrap()).map(|raster| raster.built),
        Some(keyframe.decoding_bytes())
    );
    let mut huge = LOSSY.to_vec();
    huge[14..18].copy_from_slice(&[0xff, 0x3f, 0xff, 0x3f]);
    assert!(
        kept(still(&huge)).is_none(),
        "a 16,383 pixel square keyframe"
    );
    // One declaring a partition its payload cannot fill holds that
    // partition's buffer while decoding.
    let starved = crate::vp8::tests::writer::declaring(3, 2, &[0xff_ffff], 0);
    let starved = kept(still(&fixtures::chunk(b"VP8 ", &starved))).unwrap();
    let built = super::plan::raster(&starved).unwrap().built;
    assert!(built > 16 << 20, "{built}");
    // A PNG loses the ICC profile png would inflate, and still draws.
    let mut red = png(4, 4, RED);
    let profile = [&9u32.to_be_bytes()[..], b"iCCP", b"profile\0\0", &[0; 4]].concat();
    red.splice(33..33, profile);
    let Some(ImageKind::PNG(data)) = kept(red.clone()) else {
        panic!("the PNG was dropped");
    };
    assert_eq!(data.len(), red.len() - 21);
    assert!(!data.windows(4).any(|window| window == b"iCCP"));
    let inline = format!("data:image/png;base64,{}", base64(&red));
    let frame = render(&mut *open(&image_svg(&inline)).unwrap(), DecodeTarget::Full).unwrap();
    assert_eq!(pixel(&frame, 1, 1), RED);
    let plain = png(4, 4, RED);
    assert!(matches!(kept(plain.clone()), Some(ImageKind::PNG(data)) if *data == plain));
}

fn tempfile_dir() -> std::path::PathBuf {
    let directory = std::env::temp_dir().join(format!("lt-svg-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

#[test]
fn entity_and_reference_bombs_stop_before_they_grow() {
    let laughs = r#"<?xml version="1.0"?><!DOCTYPE svg [
        <!ENTITY a "lol"><!ENTITY b "&a;&a;&a;&a;&a;&a;&a;&a;&a;&a;"><!ENTITY c "&b;&b;&b;&b;&b;&b;&b;&b;&b;&b;">
        <!ENTITY d "&c;&c;&c;&c;&c;&c;&c;&c;&c;&c;"><!ENTITY e "&d;&d;&d;&d;&d;&d;&d;&d;&d;&d;">
    ]><svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"><text>&e;</text></svg>"#;
    assert!(matches!(open(laughs), Err(ProviderError::Corrupt(_))));
    let wide = format!(
        r#"<!DOCTYPE svg [<!ENTITY big "{}">]><svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"><desc>{}</desc></svg>"#,
        "x".repeat(64 << 10),
        "&big;".repeat(2048)
    );
    assert_eq!(
        open(&wide).map(drop),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
    // A comment in the internal subset may hold `]>` and an svg tag: the
    // DOCTYPE still ends where roxmltree ends it, so the bound holds every
    // entity and the document is refused before roxmltree expands any.
    let commented = wide.replacen('[', "[<!-- ]><svg> -->", 1);
    assert!(entity_expansion(commented.as_bytes()) > 2048 * (64 << 10));
    assert_eq!(
        open(&commented).map(drop),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
    // Illustrator names its namespaces with entities; that stays readable.
    let illustrator = r#"<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd" [
        <!ENTITY ns_svg "http://www.w3.org/2000/svg">]><svg xmlns="&ns_svg;" width="2" height="2"/>"#;
    assert_eq!(open(illustrator).unwrap().describe().unwrap().width, 2);
    assert_eq!(entity_expansion(b"<svg>&amp;&#38;</svg>"), 0);
    // Two references to entities of a 23-byte DOCTYPE; `&amp;` is not one.
    let flat = br#"<!DOCTYPE svg [<!ENTITY a "b">]><svg>&a;&amp;&a;</svg>"#;
    assert_eq!(entity_expansion(flat), 2 * 23);
    let nested = br#"<!DOCTYPE svg [<!ENTITY a "&b;">]><svg>&a;</svg>"#;
    assert_eq!(entity_expansion(nested), 256 * 25);
    // A quote in a comment opens no literal.
    let quoted = br#"<!DOCTYPE svg [<!-- don't --><!ENTITY a "b">]><svg>&a;</svg>"#;
    assert_eq!(entity_expansion(quoted), 37);
    let mut uses = String::from(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="1" height="1"><g id="l0"><rect width="1" height="1"/></g>"#,
    );
    for level in 1..=8 {
        uses += &format!(r##"<g id="l{level}">"##);
        uses += &format!(r##"<use xlink:href="#l{}"/>"##, level - 1).repeat(10);
        uses += "</g>";
    }
    uses += "</svg>";
    // Parsing every copy passes the deadline before the copies add up.
    assert_eq!(
        open(&uses).map(drop),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
    // XML that would outgrow the credit is refused before it is built.
    let dense = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg">{}</svg>"#,
        "<g/>".repeat(1 << 20)
    );
    assert_eq!(
        parse(&dense, || SvgFonts::None.database()).map(drop),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
}

/// A source of `len` bytes of spaces, or endless ones without a length.
struct Spaces(Option<u64>);

impl ByteSource for Spaces {
    fn len(&self) -> Option<u64> {
        self.0
    }

    fn read_at(&self, _: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        buf.fill(b' ');
        Ok(buf.len())
    }
}

#[test]
fn documents_past_the_limits_or_outside_svg_are_refused() {
    let mut provider = SvgProvider::default();
    for source in [Spaces(Some(MAX_SVG_BYTES + 1)), Spaces(None)] {
        assert!(matches!(
            provider.open(Box::new(source)),
            Err(ProviderError::LimitExceeded(Limit::ReadBytes))
        ));
    }
    let invalid = provider.open(Box::new(Bytes(b"<svg \xff>".to_vec())));
    assert!(matches!(invalid, Err(ProviderError::Corrupt(_))));
    assert!(matches!(
        open("<svg><g></svg>"),
        Err(ProviderError::Corrupt(_))
    ));
    assert!(matches!(
        open(r#"<svg xmlns="http://www.w3.org/2000/svg" width="0" height="1"/>"#),
        Err(ProviderError::Corrupt(_))
    ));
    assert!(matches!(open("<html/>"), Err(ProviderError::Unsupported)));
    assert!(root_is_svg(HALF.as_bytes()));
}

#[test]
fn text_draws_only_with_fonts_the_policy_allows() {
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32"><text x="2" y="28" font-size="30" font-family="serif">Ag</text></svg>"#;
    let frame = render(&mut *open(svg).unwrap(), DecodeTarget::Full).unwrap();
    assert!(
        frame.pixels.iter().all(|&byte| byte == 0),
        "no fonts, no text"
    );
    let system = SvgFonts::System.database();
    assert!(
        std::sync::Arc::ptr_eq(&system, &SvgFonts::System.database()),
        "loaded once"
    );
    let mut session = SvgProvider::new(SvgFonts::System)
        .open(Box::new(Bytes(svg.as_bytes().to_vec())))
        .unwrap();
    let frame = render(&mut *session, DecodeTarget::Full).unwrap();
    assert_eq!(frame.pixels.len(), 64 * 32 * 4);
    assert_eq!(SvgProvider::input_credit(10), OPEN_FLOOR + 80);
    assert_eq!(SvgProvider::input_credit(MAX_SVG_BYTES), OPEN_BYTES);
    assert_eq!(SvgProvider::input_credit(u64::MAX), OPEN_BYTES);
}

fn chain(levels: usize) -> String {
    let mut svg =
        String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><defs>"#);
    for level in 0..levels {
        svg += &format!(
            r#"<pattern id="p{level}" width="8" height="8" patternUnits="userSpaceOnUse"><rect width="8" height="8" fill="url(#p{})"/></pattern>"#,
            level + 1
        );
    }
    svg + r#"</defs><rect width="64" height="64" fill="url(#p0)"/></svg>"#
}

#[test]
fn documents_that_crash_usvg_or_resvg_are_refused_or_rendered_within_bounds() {
    // usvg 0.46 recurses through a three-pattern cycle until the stack
    // overflows, which aborts the process.
    let cycle = r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><defs>
        <pattern id="a" width="8" height="8" patternUnits="userSpaceOnUse"><rect width="8" height="8" fill="url(#b)"/></pattern>
        <pattern id="b" width="8" height="8" patternUnits="userSpaceOnUse"><rect width="8" height="8" fill="url(#c)"/></pattern>
        <pattern id="c" width="8" height="8" patternUnits="userSpaceOnUse"><rect width="8" height="8" fill="url(#a)"/></pattern>
        </defs><rect width="64" height="64" fill="url(#a)"/></svg>"#;
    assert!(matches!(open(cycle), Err(ProviderError::Corrupt(_))));
    // A chain of 500 patterns overflowed a 2 MiB stack in usvg; on its own
    // thread it converts and renders. Past the nesting limit it is refused.
    let mut session = open(&chain(500)).unwrap();
    assert_eq!(
        render(&mut *session, DecodeTarget::Full)
            .unwrap()
            .shape
            .width,
        64
    );
    drop(session);
    assert_eq!(
        open(&chain(520)).map(drop),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
    // 1,000 nested isolated groups each hold a layer while drawing.
    let nested = |depth: usize| {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64">{}<rect width="64" height="64"/>{}</svg>"#,
            r#"<g isolation="isolate">"#.repeat(depth),
            "</g>".repeat(depth)
        )
    };
    let mut session = open(&nested(1000)).unwrap();
    let frame = render(&mut *session, DecodeTarget::Full).unwrap();
    assert!(pixel(&frame, 32, 32)[3] > 0);
    assert_eq!(
        open(&nested(1030)).map(drop),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
    // A tile of a million pixels a side opens, but no render of it fits.
    let tile = r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64"><defs>
        <pattern id="p" width="1000000" height="1000000" patternUnits="userSpaceOnUse"><rect width="1" height="1"/></pattern>
        </defs><rect width="64" height="64" fill="url(#p)"/></svg>"#;
    let mut session = open(tile).unwrap();
    assert_eq!(
        session.describe().unwrap().peak_working_set,
        BAND_BYTES + FIXED_BYTES
    );
    assert_eq!(
        session.working_set(DecodeTarget::Scaled(32)),
        Some(BAND_BYTES + FIXED_BYTES)
    );
    assert_eq!(
        render(&mut *session, DecodeTarget::Full).map(drop),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
}

#[test]
fn documents_whose_conversion_runs_away_are_refused_before_it_runs() {
    let head = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="100" height="100">"#;
    let opened = |body: &str| open(&format!("{head}{body}</svg>")).err();
    // usvg would follow these templates forever.
    for body in [
        r##"<pattern id="p1" xlink:href="#p2"/><pattern id="p2" xlink:href="#p3"/><pattern id="p3" xlink:href="#p2" width="2" height="2"><rect width="1" height="1"/></pattern><rect width="5" height="5" fill="url(#p1)"/>"##,
        r##"<filter id="f1" xlink:href="#f2"><feFlood/></filter><filter id="f2" xlink:href="#f3"/><filter id="f3" xlink:href="#f2"><feFlood/></filter><rect width="5" height="5" filter="url(#f1)"/>"##,
    ] {
        assert_eq!(
            opened(body),
            Some(ProviderError::Corrupt("SVG references form a cycle".into()))
        );
    }
    // A hundred copies of a thousand characters, from 3 KB of `tref`s.
    let text = "ab ".repeat(333);
    let trefs = r##"<tref xlink:href="#t"/>"##.repeat(100);
    assert_eq!(
        opened(&format!(
            r#"<defs><text id="t">{text}</text></defs><text>{trefs}</text>"#
        )),
        Some(ProviderError::LimitExceeded(Limit::Memory))
    );
    // A cheap pattern ahead of a costly one with its id: usvg uses the last.
    let cheap = r#"<pattern id="p" width="1" height="1"><rect width="1" height="1"/></pattern>"#;
    let dear: String = (0..400)
        .map(|x| format!(r#"<rect x="{x}" width="1" height="1"/>"#))
        .collect();
    let shapes: String = (0..800)
        .map(|x| {
            format!(
                r#"<rect x="{}" width="1" height="1" fill="url(#p)"/>"#,
                x % 100
            )
        })
        .collect();
    assert_eq!(
        opened(&format!(
            r#"<defs>{cheap}<pattern id="p" width="1" height="1">{dear}</pattern></defs>{shapes}"#
        )),
        Some(ProviderError::LimitExceeded(Limit::Memory))
    );
}

#[test]
fn text_usvg_could_never_finish_laying_out_is_refused_before_it_starts() {
    // A glyph 5 * 10^20 along a segment 1.5 * 10^21 long: kurbo cannot narrow
    // where it lies to the accuracy usvg 0.46 asks, and the conversion
    // thread would never return.
    let svg = |family: &str| {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" font-family="'{family}', serif"><defs><path id="p" d="M0 0 L1.5e21 0"/></defs><text font-size="10"><textPath href="#p" startOffset="5e20">a</textPath></text></svg>"##
        )
    };
    let opened = |fonts: SvgFonts, family: &str| {
        SvgProvider::new(fonts)
            .open(Box::new(Bytes(svg(family).into_bytes())))
            .map(drop)
    };
    // Without a face usvg places no glyph, so the document opens.
    assert_eq!(opened(SvgFonts::None, "serif"), Ok(()));
    // With a family of the system's that draws it, it is refused.
    let system = SvgFonts::System.database();
    let family = system
        .faces()
        .filter(|face| {
            system
                .with_face_data(face.id, |data, index| {
                    ttf_parser::Face::parse(data, index)
                        .is_ok_and(|face| face.glyph_index('a').is_some())
                })
                .unwrap_or(false)
        })
        .flat_map(|face| face.families.first())
        .map(|(name, _)| name.clone())
        .find(|name| !name.contains(['\'', '"', '&', '<']));
    match family {
        Some(family) => assert_eq!(
            opened(SvgFonts::System, &family),
            Err(ProviderError::LimitExceeded(Limit::Deadline)),
            "{family}"
        ),
        None => assert_eq!(opened(SvgFonts::System, "serif"), Ok(())),
    }
}

/// A document of `body` with the SVG and XLink namespaces.
fn svg_of(body: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="10" height="10">{body}</svg>"#
    )
}

/// Opens `svg` and how long opening took.
fn timed(svg: &str) -> (Result<(), ProviderError>, std::time::Duration) {
    let start = std::time::Instant::now();
    let opened = open(svg).map(|_| ());
    (opened, start.elapsed())
}

#[test]
fn text_a_use_copies_from_an_element_usvg_drops_is_priced() {
    // A family list of 10,000 names that each of 400 spans copies, in
    // text that only a `use` reaches: 117.7 MB opened against 17.3 MB.
    let families = (0..10_000)
        .map(|index| format!("f{index}"))
        .collect::<Vec<_>>()
        .join(",");
    let listed = svg_of(&format!(
        r##"<metadata><text id="evil" font-family="{families}">{}</text></metadata><use href="#evil"/>"##,
        "<tspan>a</tspan>".repeat(400)
    ));
    // A dash list of 50,000 values copied into each of 100 spans, within
    // a `use`'s own children: 60.7 MB.
    let dashed = svg_of(&format!(
        r##"<use href="#none"><text id="evil" stroke="black" stroke-dasharray="{}">{}</text></use><use href="#evil"/>"##,
        "1 ".repeat(50_000),
        "<tspan>a</tspan>".repeat(100)
    ));
    for (case, svg) in [("family list", listed), ("dash list", dashed)] {
        let (opened, took) = timed(&svg);
        assert_eq!(
            opened,
            Err(ProviderError::LimitExceeded(Limit::Memory)),
            "{case}"
        );
        assert!(took.as_secs_f64() < 1.0, "{case} took {took:?}");
    }
}

#[test]
fn css_that_errs_at_every_value_is_refused_before_simplecss_runs() {
    // simplecss places each failed unit by scanning from the start, so
    // 32,000 unitless numbers took 14.8 s to open.
    let ones = "1 ".repeat(32_000);
    for (case, body) in [
        ("style attribute", format!(r#"<g style="a:{ones}"/>"#)),
        (
            "style sheet",
            format!("<style>g {{ a: {ones}; }}</style><g/>"),
        ),
    ] {
        let (opened, took) = timed(&svg_of(&body));
        assert_eq!(
            opened,
            Err(ProviderError::LimitExceeded(Limit::Deadline)),
            "{case}"
        );
        assert!(took.as_secs_f64() < 1.0, "{case} took {took:?}");
    }
    // A few such errors are nothing.
    let (opened, _) = timed(&svg_of(
        r#"<style>g { a: 1 2 3; }</style><g style="b:1 2 3"/>"#,
    ));
    assert_eq!(opened, Ok(()));
}

#[test]
fn text_within_text_is_never_laid_out() {
    // usvg ignores a `text` within another, so 900 of them nested around
    // a span of 20,000 positions are not laid out at each depth: they took
    // 2.6 s to open.
    let body = format!(
        r#"{}<tspan x="{}">a</tspan>{}"#,
        "<text>".repeat(900),
        "1 ".repeat(20_000),
        "</text>".repeat(900)
    );
    let (opened, took) = timed(&svg_of(&body));
    assert_eq!(opened, Ok(()));
    assert!(took.as_secs_f64() < 1.0, "took {took:?}");
}

/// Opens `svg` on a thread, giving up after `seconds`: `None` when it is
/// still running.
fn within(seconds: f64, svg: String) -> Option<Result<(), ProviderError>> {
    let start = std::time::Instant::now();
    let opening = std::thread::spawn(move || open(&svg).map(|_| ()));
    while !opening.is_finished() {
        if start.elapsed().as_secs_f64() > seconds {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    Some(
        opening
            .join()
            .unwrap_or(Err(ProviderError::Corrupt("panicked".into()))),
    )
}

#[test]
fn a_copied_element_never_shadows_the_id_usvg_links() {
    // usvg drops the ids of what a `use` copies, so `p2` links to the
    // pattern in `defs`, whose templates loop: usvg's walk never ended.
    let looped = svg_of(
        r##"<defs><pattern id="p1" xlink:href="#p2"/><pattern id="p2" xlink:href="#p3"/><pattern id="p3" xlink:href="#p2" width="2" height="2"><rect width="1" height="1"/></pattern></defs><metadata><g id="wrap"><pattern id="p2" width="1" height="1"/></g></metadata><use href="#wrap"/><rect width="5" height="5" fill="url(#p1)"/>"##,
    );
    assert_eq!(
        within(2.0, looped),
        Some(Err(ProviderError::Corrupt(
            "SVG references form a cycle".into()
        )))
    );
    // A pattern of 400 squares filling 1,200 shapes, shadowed by an empty
    // copy: 148.4 MiB held against a 16.6 MiB credit.
    let shadowed = svg_of(&format!(
        r##"<defs><pattern id="p" width="1" height="1">{}</pattern></defs><metadata><g id="wrap"><pattern id="p"/></g></metadata><use href="#wrap"/>{}"##,
        r#"<rect width="1" height="1"/>"#.repeat(400),
        r#"<rect width="5" height="5" fill="url(#p)"/>"#.repeat(1200)
    ));
    assert_eq!(
        within(5.0, shadowed),
        Some(Err(ProviderError::LimitExceeded(Limit::Memory)))
    );
}

/// A resource of kind `kind`, which nothing uses, holding `l0` and `use`
/// fan-outs of `fans` copies each, `l1` to `ln`.
fn unused_fan_out(kind: &str, l0: &str, fans: &[usize]) -> String {
    fan_out_within(("", ""), kind, l0, fans)
}

/// [`unused_fan_out`] with `wrap` around the resource.
fn fan_out_within(wrap: (&str, &str), kind: &str, l0: &str, fans: &[usize]) -> String {
    let mut body = format!(r#"{}<{kind} id="unused"><g id="l0">{l0}</g>"#, wrap.0);
    for (level, &copies) in fans.iter().enumerate() {
        body += &format!(
            r#"<g id="l{}">{}</g>"#,
            level + 1,
            format!(r##"<use href="#l{level}"/>"##).repeat(copies)
        );
    }
    body += &format!("</{kind}>{}", wrap.1);
    svg_of(&body)
}

#[test]
fn every_use_within_a_resource_is_copied_whether_or_not_it_is_used() {
    // 20,000 copies of an 8 KiB style: 174.3 MiB held against 16.1 MiB.
    let style = format!(
        r#"<rect width="1" height="1" style="font-family:{}"/>"#,
        "a".repeat(8192)
    );
    assert_eq!(
        within(5.0, unused_fan_out("pattern", &style, &[10, 10, 10, 20])),
        Some(Err(ProviderError::LimitExceeded(Limit::Memory)))
    );
    // 1,000 copies of a style that errs at each of 2,000 values, parsed
    // again for each copy: it ran past 30 s.
    let erring = format!(r#"<g style="a:{}"/>"#, "1 ".repeat(2000));
    for kind in [
        "pattern",
        "mask",
        "clipPath",
        "filter",
        "marker",
        "linearGradient",
    ] {
        assert_eq!(
            within(2.0, unused_fan_out(kind, &erring, &[10, 10, 10])),
            Some(Err(ProviderError::LimitExceeded(Limit::Deadline))),
            "{kind}"
        );
    }
}

#[test]
fn every_use_within_a_copied_resource_is_copied_too() {
    // usvg parses a resource a `use` copies out of `metadata` like one in
    // place, so the uses in it are copied too: 174.3 MiB held against
    // 16.1 MiB, and 12.8 s for the erring style.
    let style = format!(
        r#"<rect width="1" height="1" style="font-family:{}"/>"#,
        "a".repeat(8192)
    );
    let erring = format!(r#"<g style="a:{}"/>"#, "1 ".repeat(2000));
    for wrap in [
        ("<metadata>", r##"</metadata><use href="#unused"/>"##),
        (
            r#"<metadata><defs id="d">"#,
            r##"</defs></metadata><use href="#d"/>"##,
        ),
    ] {
        assert_eq!(
            within(
                5.0,
                fan_out_within(wrap, "pattern", &style, &[10, 10, 10, 20])
            ),
            Some(Err(ProviderError::LimitExceeded(Limit::Memory))),
            "{wrap:?}"
        );
        assert_eq!(
            within(2.0, fan_out_within(wrap, "pattern", &erring, &[10, 10, 10])),
            Some(Err(ProviderError::LimitExceeded(Limit::Deadline))),
            "{wrap:?}"
        );
    }
}

#[test]
fn every_copy_of_text_holds_its_text_nodes() {
    // 4,000 copies of 64 KiB of text: 321.0 MiB held against 16.5 MiB.
    let long = format!("<text>{}</text>", "a".repeat(1 << 16));
    // 400 text nodes split by comments, in 2,000 copies: 60.6 MiB.
    let split = format!("<text>{}</text>", "a<!-- -->".repeat(400));
    for (name, l0, fans) in [
        ("long", &long, &[10, 10, 10, 4][..]),
        ("split", &split, &[10, 10, 10][..]),
        ("split", &split, &[10, 10, 10, 2][..]),
    ] {
        assert_eq!(
            within(5.0, unused_fan_out("pattern", l0, fans)),
            Some(Err(ProviderError::LimitExceeded(Limit::Memory))),
            "{name} {fans:?}"
        );
    }
}

#[test]
fn the_id_of_a_copied_span_is_linked_for_every_copy() {
    // usvg keeps a copied span's id and copies and hashes it into its
    // links for every copy: 12 GB for 6,000 copies of a 2 MB id ran past
    // 30 s.
    let mut body = format!(
        r#"<pattern id="unused"><text id="l0"><tspan id="{}"/></text>"#,
        "x".repeat(2_000_000)
    );
    for (level, copies) in [10, 10, 10, 6].into_iter().enumerate() {
        body += &format!(
            r#"<g id="l{}">{}</g>"#,
            level + 1,
            format!(r##"<use href="#l{level}"/>"##).repeat(copies)
        );
    }
    assert_eq!(
        within(2.0, svg_of(&(body + "</pattern>"))),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn a_use_searches_everything_its_target_holds_every_time() {
    // usvg resolves the link of every `use` within a `use`'s target, even
    // one in an element it drops, to find one that leads back, at every
    // `use`: 2,000 searches past a 2 MB link took 25.8 s.
    let svg = svg_of(&format!(
        r##"<g id="t"><metadata><use href="#{}"/></metadata></g>{}"##,
        "x".repeat(2_000_000),
        r##"<use href="#t"/>"##.repeat(2_000)
    ));
    assert_eq!(
        within(2.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn every_copy_of_a_use_resolves_its_link_whether_or_not_it_names_anything() {
    // 1,000 copies of a `use` whose 2 MB link names nothing: 13.6 s.
    let mut body = format!(
        r##"<pattern id="unused"><use id="l0" href="#{}"/>"##,
        "x".repeat(2_000_000)
    );
    for (level, copies) in [10, 10, 10].into_iter().enumerate() {
        body += &format!(
            r#"<g id="l{}">{}</g>"#,
            level + 1,
            format!(r##"<use href="#l{level}"/>"##).repeat(copies)
        );
    }
    assert_eq!(
        within(2.0, svg_of(&(body + "</pattern>"))),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn a_selector_reads_the_whole_value_it_tests_in_every_copy() {
    // Ten class rules tested against a 1 MB class in 100 copies: 9.4 s.
    let rules: String = (0..10)
        .map(|rule| format!(".z{rule}{{fill:red}}"))
        .collect();
    let classed = format!(r#"<rect class="{}"/>"#, "a ".repeat(500_000));
    let svg = unused_fan_out("pattern", &classed, &[10, 10]).replacen(
        r#"<pattern"#,
        &format!("<style>{rules}</style><pattern"),
        1,
    );
    assert_eq!(
        within(2.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn breaking_recursive_resources_is_counted_pass_by_pass() {
    // A resource links 200 times to a group of 1,000 elements, and 300
    // times to itself: usvg walks it all again for every link back, 2.2 s
    // for 100 of them.
    let big = format!(r#"<g id="big">{}</g>"#, "<g/>".repeat(1000));
    for (kind, property) in [
        ("pattern", "fill"),
        ("pattern", "stroke"),
        ("clipPath", "clip-path"),
        ("mask", "mask"),
        ("filter", "filter"),
    ] {
        let svg = svg_of(&format!(
            r##"{big}<{kind} id="r">{}{}</{kind}>"##,
            format!(r##"<rect {property}="url(#big)"/>"##).repeat(200),
            format!(r##"<rect {property}="url(#r)"/>"##).repeat(300),
        ));
        assert_eq!(
            within(2.0, svg),
            Some(Err(ProviderError::LimitExceeded(Limit::Deadline))),
            "{kind} {property}"
        );
    }
    // Without a link back, one pass still walks the group once for every
    // link to it: 16,000 links to 16,000 elements, with a comment that
    // lends the document the credit to hold them.
    let svg = svg_of(&format!(
        r##"<!--{}--><g id="big">{}</g><pattern id="p">{}</pattern>"##,
        "x".repeat(3 << 20),
        "<g/>".repeat(16_000),
        r##"<rect fill="url(#big)"/>"##.repeat(16_000),
    ));
    assert_eq!(
        within(2.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn an_element_of_many_attributes_is_refused_before_roxmltree_compares_them() {
    // roxmltree compares each attribute with those before it: 40,000 on
    // one element took 20.3 s.
    let attributes: String = (0..40_000).map(|at| format!(r#" x:a{at}="""#)).collect();
    let svg = svg_of(&format!(r#"<g xmlns:x="urn:x"{attributes}/>"#));
    assert_eq!(
        within(2.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
    // Quoted, commented or declared `=` are not attributes.
    let quoted: String = (0..40_000).map(|at| format!("a{at}=")).collect();
    for body in [
        format!(r#"<g data="{quoted}"/>"#),
        format!("<!--{quoted}-->"),
        format!("<![CDATA[{quoted}]]>"),
    ] {
        assert!(
            super::survey::parse_time(svg_of(&body).as_bytes()).is_ok(),
            "{body:.40}"
        );
    }
}

#[test]
fn a_property_of_inherit_takes_the_value_usvg_gives_it_in_recursive_fixes() {
    // usvg resolves `inherit` before it breaks recursive resources, so 400
    // children inheriting a link to a group of 2,000 elements and 300
    // inheriting a link back took 9.1 s.
    let big = format!(r#"<defs><g id="big">{}</g></defs>"#, "<g/>".repeat(2000));
    for (kind, property) in [("pattern", "fill"), ("clipPath", "clip-path")] {
        let inheriting = format!(r#"<g {property}="inherit"/>"#);
        let svg = svg_of(&format!(
            r##"{big}<{kind} id="r"><g {property}="url(#big)">{}</g><g {property}="url(#r)">{}</g></{kind}>"##,
            inheriting.repeat(400),
            inheriting.repeat(300),
        ));
        assert_eq!(
            within(2.0, svg),
            Some(Err(ProviderError::LimitExceeded(Limit::Deadline))),
            "{kind}"
        );
    }
    // Children a `use` copies inherit what the `use` holds.
    let svg = svg_of(&format!(
        r##"{big}<defs><g id="kids">{}</g></defs><pattern id="r"><use href="#kids" fill="url(#big)"/><use href="#kids" fill="url(#r)"/></pattern>"##,
        r#"<g fill="inherit"/>"#.repeat(400),
    ));
    assert_eq!(
        within(2.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

/// A comment that gives a document the most credit.
fn credit() -> String {
    format!("<!--{}-->", "x".repeat(14 << 20))
}

#[test]
fn usvg_collecting_its_paint_servers_is_priced() {
    // usvg gives every path an `objectBoundingBox` gradient paints its own
    // copy, then collects them, comparing each with every one before it:
    // 120,000 fills and strokes of one gradient.
    let svg = svg_of(&format!(
        r##"{}<defs><linearGradient id="g"><stop offset="0"/><stop offset="1" stop-color="red"/></linearGradient></defs>{}"##,
        credit(),
        r#"<rect width="5" height="5" fill="url(#g)" stroke="url(#g)"/>"#.repeat(60_000)
    ));
    assert_eq!(
        within(5.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn what_a_copy_builds_is_collected_for_every_copy() {
    // 100 filter functions in a group 1,000 `use` elements copy: usvg
    // builds and collects 100,000 filters, though the survey priced the
    // group once.
    let functions = "invert(1) ".repeat(100);
    let copied = svg_of(&format!(
        r##"{}<defs><g id="k"><rect width="1" height="1" filter="{functions}"/></g></defs>{}"##,
        credit(),
        r##"<use href="#k"/>"##.repeat(1000)
    ));
    // A pattern painting 1,000 rects whose 50 rects are filled and stroked
    // with a gradient: usvg copies the pattern for each rect, and the
    // gradient for each path of each copy, 100,000 in all.
    let painted = svg_of(&format!(
        r##"{}<defs><linearGradient id="g"><stop offset="0"/><stop offset="1" stop-color="red"/></linearGradient><pattern id="p" width="1" height="1">{}</pattern></defs>{}"##,
        credit(),
        r#"<rect width="1" height="1" fill="url(#g)" stroke="url(#g)"/>"#.repeat(50),
        r#"<rect width="5" height="5" fill="url(#p)"/>"#.repeat(1000)
    ));
    for (name, svg) in [("copied", copied), ("painted", painted)] {
        assert_eq!(
            within(5.0, svg),
            Some(Err(ProviderError::LimitExceeded(Limit::Deadline))),
            "{name}"
        );
    }
    // The copies of a pattern share the filters within it, which usvg
    // builds once.
    let shared = svg_of(&format!(
        r##"{}<defs><pattern id="p" width="1" height="1"><rect width="1" height="1" filter="{functions}"/></pattern></defs>{}"##,
        credit(),
        r#"<rect width="5" height="5" fill="url(#p)"/>"#.repeat(1000)
    ));
    assert_eq!(within(5.0, shared), Some(Ok(())));
}

#[test]
fn the_clip_path_a_clip_path_links_is_collected_too() {
    // 60,000 rects clipped by a clip path that is clipped in turn: usvg
    // collects both for each, and comparing 120,000 takes longer than
    // converting them could hold; uncounted, the sub-clip let 37,000 open
    // in 6.71 s.
    let svg = svg_of(&format!(
        r##"{}<defs><clipPath id="c2"><rect width="5" height="5"/></clipPath><clipPath id="c1" clipPathUnits="objectBoundingBox" clip-path="url(#c2)"><rect width="1" height="1"/></clipPath></defs>{}"##,
        credit(),
        r#"<rect width="5" height="5" clip-path="url(#c1)"/>"#.repeat(60_000)
    ));
    assert_eq!(
        within(5.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn a_use_usvg_skips_never_hides_a_looping_template() {
    // The span a `use` usvg skips would copy hid `p2`, whose templates
    // loop: usvg's walk never ended.
    let svg = svg_of(
        r##"<defs><pattern id="p1" xlink:href="#p2"/><pattern id="p2" xlink:href="#p3"/><pattern id="p3" xlink:href="#p2" width="2" height="2"><rect width="1" height="1"/></pattern></defs><pattern id="unused2"><metadata><g id="g"><text><tspan id="p2"/></text><metadata><use href="#g"/></metadata></g></metadata></pattern><pattern id="unused"><use href="#g"/></pattern><rect width="5" height="5" fill="url(#p1)"/>"##,
    );
    assert!(matches!(
        within(3.0, svg),
        Some(Err(ProviderError::Corrupt(_)))
    ));
}

#[test]
fn what_a_copied_span_inherits_is_read_through_its_use() {
    // 400 `feImage` elements linking to a span of copied text whose filter
    // list, 200,000 blurs, it inherits from the `use` that copies it: usvg
    // reads the list for each, which took over 15 s.
    let images = svg_of(&format!(
        r##"<metadata><text id="t" filter="inherit"><tspan id="r" filter="inherit">a</tspan></text></metadata><pattern id="unused"><use href="#t" filter="{}"/></pattern><g id="f">{}</g>"##,
        "blur(1px) ".repeat(200_000),
        r##"<feImage href="#r"/>"##.repeat(400)
    ));
    assert_eq!(
        within(5.0, images),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn a_copied_span_inherits_its_filter_apart_from_its_fill() {
    // A fill read first through the same copy had answered for the filter
    // list 400 `feImage` elements read, 200,000 blurs: 10.5 s.
    let svg = svg_of(&format!(
        r##"<metadata><text id="t" filter="inherit"><tspan id="r" filter="inherit">a</tspan></text></metadata><pattern id="unused"><use href="#t" filter="{}"/></pattern><rect width="1" height="1" fill="url(#r)"/><defs><filter id="f">{}</filter></defs>"##,
        "blur(1px) ".repeat(200_000),
        r##"<feImage href="#r"/>"##.repeat(400)
    ));
    assert_eq!(
        within(5.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn a_copied_span_links_back_through_what_its_use_gives_it() {
    // A pattern whose rect links to a span of copied text, whose 10,000
    // spans inherit the fill the `use` that copies it gives: each links
    // back to the pattern, a pass of usvg's for each, which opened in 10 s
    // with the span read where it lies in the XML.
    let painted = svg_of(&format!(
        r##"{}<metadata><text id="t"><tspan id="r">{}</tspan></text></metadata><defs><pattern id="p" width="1" height="1"><rect width="1" height="1" fill="url(#r)"/></pattern></defs><use href="#t" fill="url(#p)"/>"##,
        credit(),
        r#"<tspan fill="inherit">a</tspan>"#.repeat(10_000)
    ));
    assert_eq!(
        within(5.0, painted),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn a_shared_filter_collected_late_is_compared_with_every_one_before_it() {
    // 60 filters within a pattern 1,800 rects paint, collected after
    // 40,000 others: each copy's are compared with all 40,000 before they
    // match, not half.
    let svg = svg_of(&format!(
        r##"{}<rect width="1" height="1" filter="{}"/><defs><pattern id="p" width="1" height="1">{}</pattern></defs>{}"##,
        credit(),
        "invert(1) ".repeat(40_000),
        r#"<rect width="1" height="1" filter="invert(1)"/>"#.repeat(60),
        r#"<rect width="5" height="5" fill="url(#p)"/>"#.repeat(1800)
    ));
    assert_eq!(
        within(5.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn a_use_paints_what_it_copies_with_its_own_paint() {
    // The paint a `use` gives what it copies as `context-fill` loops back
    // through patterns: usvg's stack overflowed on 250 bytes. usvg
    // converts a `use`'s paint whether or not anything paints with it.
    for paint in ["context-fill", "red"] {
        let looped = svg_of(&format!(
            r##"<defs><pattern id="p1" width="1" height="1"><use href="#r" fill="url(#p2)"/></pattern><pattern id="p2" width="1" height="1"><use href="#r" fill="url(#p3)"/></pattern><pattern id="p3" width="1" height="1"><use href="#r" fill="url(#p1)"/></pattern><rect id="r" width="1" height="1" fill="{paint}"/></defs><use href="#r" fill="url(#p1)"/>"##
        ));
        assert!(
            matches!(within(3.0, looped), Some(Err(ProviderError::Corrupt(_)))),
            "{paint}"
        );
    }
    // 500 rects filled and stroked with the gradients of each of 100
    // `use` elements copying them: a gradient for each, 100,000, which
    // usvg collected in 11.1 s.
    let collected = svg_of(&format!(
        r##"{}<defs><linearGradient id="g"><stop offset="0"/><stop offset="1" stop-color="red"/></linearGradient><g id="s">{}</g></defs>{}"##,
        credit(),
        r#"<rect width="5" height="5" fill="context-fill" stroke="context-stroke"/>"#.repeat(500),
        r##"<use href="#s" fill="url(#g)" stroke="url(#g)"/>"##.repeat(100)
    ));
    assert_eq!(
        within(5.0, collected),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn a_pattern_cycle_declared_outside_the_pattern_is_refused() {
    // usvg breaks a pattern's link to itself only where an element within
    // the pattern declares it; inherited from a group around it, its stack
    // overflowed on 239 bytes.
    let inherited = svg_of(
        r##"<g fill="url(#p1)"><pattern id="p1" width="1" height="1"><rect width="1" height="1"/></pattern><rect width="1" height="1"/></g>"##,
    );
    assert!(matches!(
        within(3.0, inherited),
        Some(Err(ProviderError::Corrupt(_)))
    ));
    let declared = svg_of(
        r##"<defs><pattern id="p1" width="1" height="1"><rect width="1" height="1" fill="url(#p1)"/></pattern></defs><rect width="1" height="1" fill="url(#p1)"/>"##,
    );
    assert_eq!(within(3.0, declared), Some(Ok(())));
}

#[test]
fn every_use_parses_its_dash_list_again() {
    // 11,111 copies of empty groups, four levels of ten, under a dash list
    // of 200 KB: usvg parsed it for each, 13.7 s.
    let levels: String = (1..=4)
        .map(|level| {
            format!(
                r##"<g id="u{level}">{}</g>"##,
                format!(r##"<use href="#u{}"/>"##, level - 1).repeat(10)
            )
        })
        .collect();
    let svg = svg_of(&format!(
        r##"<defs><g id="u0"/>{levels}</defs><g stroke="red" stroke-dasharray="{}"><use href="#u4"/></g>"##,
        "1 ".repeat(100_000)
    ));
    assert_eq!(
        within(5.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn input_names_are_compared_with_results_byte_by_byte() {
    // 5,000 inputs naming no result, each compared with 5,000 results of
    // its length, 2,000 bytes, that differ only at their ends, for each of
    // two rects.
    let stem = "a".repeat(1996);
    let results: String = (0..5000)
        .map(|at| format!(r#"<feFlood result="{stem}{at:04}"/>"#))
        .collect();
    let inputs = format!(r#"<feOffset in="{stem}none"/>"#).repeat(5000);
    let svg = svg_of(&format!(
        r#"<defs><filter id="f">{results}{inputs}</filter></defs>{}"#,
        r#"<rect width="5" height="5" filter="url(#f)"/>"#.repeat(2)
    ));
    assert_eq!(
        within(5.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn a_filter_template_is_priced_and_its_cycles_refused() {
    // usvg breaks a cycle through an `feImage` only when its own filter is
    // named; through a template's, its stack overflowed on 258 bytes.
    let looped = svg_of(
        r##"<defs><filter id="tpl"><feImage href="#g"/></filter><filter id="f" href="#tpl"/></defs><g id="g" filter="url(#f)"><rect width="1" height="1"/></g>"##,
    );
    assert!(matches!(
        within(3.0, looped),
        Some(Err(ProviderError::Corrupt(_)))
    ));
    // Named directly, the cycle is broken and the document opens.
    let broken = svg_of(
        r##"<defs><filter id="f"><feImage href="#g"/></filter></defs><g id="g" filter="url(#f)"><rect width="1" height="1"/></g>"##,
    );
    assert_eq!(within(3.0, broken), Some(Ok(())));
}

#[test]
fn every_copy_of_a_pattern_visits_its_shared_filters_as_usvg_collects() {
    // 80 filters within a pattern 1,800 rects paint, after 50,000 others:
    // the copies share the 80, but usvg compares each copy's with every
    // filter collected, which took over 15 s.
    let svg = svg_of(&format!(
        r##"{}<rect width="1" height="1" filter="{}"/><defs><pattern id="p" width="1" height="1">{}</pattern></defs>{}"##,
        credit(),
        "invert(1) ".repeat(50_000),
        r#"<rect width="1" height="1" filter="invert(1)"/>"#.repeat(80),
        r#"<rect width="5" height="5" fill="url(#p)"/>"#.repeat(1800)
    ));
    assert_eq!(
        within(5.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn every_text_node_a_tref_copies_is_read_once_for_the_fonts() {
    // 2,000 nested groups around a megabyte of text, each named by a
    // `tref`: the text was read again for each.
    let open: String = (0..2000).map(|at| format!(r#"<g id="a{at}">"#)).collect();
    let trefs: String = (0..2000)
        .map(|at| format!(r##"<tref href="#a{at}"/>"##))
        .collect();
    let svg = svg_of(&format!(
        "<defs>{open}<text>{}</text>{}</defs><text>{trefs}</text>",
        "a".repeat(1 << 20),
        "</g>".repeat(2000)
    ));
    let start = std::time::Instant::now();
    let opening = std::thread::spawn(move || {
        SvgProvider::new(SvgFonts::System)
            .open(Box::new(Bytes(svg.into_bytes())))
            .map(drop)
    });
    while !opening.is_finished() && start.elapsed().as_secs_f64() < 2.0 {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(opening.is_finished(), "{:?}", start.elapsed());
}

#[test]
fn a_marker_inherits_the_context_paint_of_its_ancestors() {
    // A marker under a group filled with `context-fill` copies the marked
    // path's pattern of 400 rects at each of 2,000 vertices: 246.6 MB held
    // against 16.9 MB.
    let pattern = format!(
        r#"<pattern id="p" width="1" height="1">{}</pattern>"#,
        r#"<rect width="1" height="1"/>"#.repeat(400)
    );
    let d = format!("M0 0{}", " L1 1".repeat(2000));
    for (sheet, group, paint) in [
        ("", r#"fill="context-fill""#, "fill"),
        ("", r#"stroke="context-stroke""#, "stroke"),
        (
            "<style>g.c{fill:context-fill}</style>",
            r#"class="c""#,
            "fill",
        ),
    ] {
        let svg = svg_of(&format!(
            r##"{sheet}<defs>{pattern}<g {group}><marker id="m"><rect width="5" height="5"/></marker></g></defs><path {paint}="url(#p)" marker-mid="url(#m)" d="{d}"/>"##
        ));
        assert_eq!(
            within(5.0, svg),
            Some(Err(ProviderError::LimitExceeded(Limit::Memory))),
            "{group}"
        );
    }
}

#[test]
fn an_inherited_list_is_read_once() {
    // 3,000 children inheriting a list of 10,000 links: each child had the
    // list read again, 10.6 s for a clip path. usvg reads one link of a
    // clip path or mask, and this list holds none it can parse.
    for property in ["clip-path", "mask", "filter"] {
        let svg = svg_of(&format!(
            r##"<defs><clipPath id="x"/></defs><g {property}="{}">{}</g>"##,
            "url(#x) ".repeat(10_000),
            format!(r#"<g {property}="inherit"/>"#).repeat(3000)
        ));
        let start = std::time::Instant::now();
        let opened = within(1.0, svg);
        assert!(opened.is_some(), "{property}: {:?}", start.elapsed());
    }
}

#[test]
fn shorthand_attributes_are_no_property_usvg_reads() {
    // usvg expands `marker` and `font` only in styles, so as attributes
    // they leave `marker-mid` and `font-family` beside them standing: 67.4
    // MB held with markers at 2,000 vertices, and family lists of 10,000
    // names in 400 spans.
    let marker = svg_of(&format!(
        r##"<defs><marker id="m">{}</marker></defs><path marker="none" marker-mid="url(#m)" d="M0 0{}"/>"##,
        r#"<rect width="1" height="1"/>"#.repeat(100),
        " L1 1".repeat(2000)
    ));
    let families = (0..10_000)
        .map(|index| format!("f{index}"))
        .collect::<Vec<_>>()
        .join(",");
    let font = svg_of(&format!(
        r#"<text font="12px a" font-family="{families}">{}</text>"#,
        "<tspan>a</tspan>".repeat(400)
    ));
    for (name, svg) in [("marker", marker), ("font", font)] {
        assert_eq!(
            within(5.0, svg),
            Some(Err(ProviderError::LimitExceeded(Limit::Memory))),
            "{name}"
        );
    }
}

#[test]
fn an_inherit_keeps_the_importance_of_what_it_copies() {
    // usvg copies an `!important` value into an `inherit`, which the
    // element's own `style` then leaves in place: 1,200 rects filled with a
    // pattern of 400 held 155.6 MB against 17.5 MB.
    let pattern = format!(
        r#"<defs><pattern id="p" width="1" height="1">{}</pattern></defs>"#,
        r#"<rect width="1" height="1"/>"#.repeat(400)
    );
    for (sheet, group, rect) in [
        (
            "",
            r#"style="fill:url(#p) !important""#,
            r#"fill="inherit" style="fill:none""#,
        ),
        (
            "",
            r#"style="fill:url(#p) !important""#,
            r#"style="fill:inherit;fill:none""#,
        ),
        (
            "<style>#a{fill:url(#p) !important} rect{fill:inherit}</style>",
            r#"id="a""#,
            r#"style="fill:none""#,
        ),
    ] {
        let svg = svg_of(&format!(
            r#"{sheet}{pattern}<g {group}>{}</g>"#,
            format!(r#"<rect width="5" height="5" {rect}/>"#).repeat(1200)
        ));
        assert_eq!(
            within(5.0, svg),
            Some(Err(ProviderError::LimitExceeded(Limit::Memory))),
            "{rect}"
        );
    }
    // Recursive fixes follow the value kept: 9.6 s.
    let svg = svg_of(&format!(
        r##"<defs><g id="big">{}</g><pattern id="p" style="fill:url(#p) !important"><g style="fill:url(#big) !important">{}</g>{}</pattern></defs>"##,
        "<g/>".repeat(2000),
        r#"<g fill="inherit" style="fill:none"/>"#.repeat(400),
        r#"<g fill="inherit" style="fill:none"/>"#.repeat(300),
    ));
    assert_eq!(
        within(2.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
    // So does every `feImage` reading a filter list, here its parent's
    // copied: past 15 s.
    let svg = svg_of(&format!(
        r##"<defs><g style="filter:{} !important"><g id="r" filter="inherit" style="filter:none"/></g><feImage id="fi" href="#r"/></defs><filter id="u">{}</filter>"##,
        "blur(1px) ".repeat(200_000),
        r##"<use href="#fi"/>"##.repeat(400),
    ));
    assert_eq!(
        within(2.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn a_reference_list_is_read_once_for_each_element_and_charged_for_each_copy() {
    // An element whose filter list names a filter 20,000 times, and 100
    // `feImage` elements in that filter linking back to it: usvg drops the
    // links back, so no price within was kept, and the survey priced the
    // filter again for every name, past 30 s.
    let looped = svg_of(&format!(
        r##"<defs><g id="r" filter="{}"/></defs><filter id="f">{}</filter>"##,
        "url(#f) ".repeat(20_000),
        r##"<feImage href="#r"/>"##.repeat(100),
    ));
    // 2,000 copies, each its own context, of an element naming an empty
    // filter 20,000 times: the survey read the list again for each copy,
    // past 30 s, and usvg looks up and converts the filter for every name
    // of every copy, 850 ns each.
    let copied = svg_of(&format!(
        r##"<defs><filter id="f"/><g id="r"><rect width="1" height="1" filter="{}"/></g></defs>{}"##,
        "url(#f) ".repeat(20_000),
        (0..2000)
            .map(|at| format!(r##"<use href="#r" stroke-width="{at}"/>"##))
            .collect::<String>()
    ));
    // The same list naming the filter as `url (#f)`, which usvg reads as
    // a link too.
    let spaced = copied.replace("url(#f)", "url (#f)");
    for (name, svg) in [("looped", looped), ("copied", copied), ("spaced", spaced)] {
        assert_eq!(
            within(1.0, svg),
            Some(Err(ProviderError::LimitExceeded(Limit::Deadline))),
            "{name}"
        );
    }
}

#[test]
fn every_fe_image_reads_the_filter_list_of_what_it_names() {
    // 400 `feImage` elements in a filter no one uses, naming an element
    // with a 2 MB filter list: 200 took 12.5 s.
    let svg = svg_of(&format!(
        r##"<defs><g id="r" filter="{}"/></defs><filter id="f">{}</filter>"##,
        "blur(1px) ".repeat(200_000),
        r##"<feImage href="#r"/>"##.repeat(400),
    ));
    assert_eq!(
        within(2.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
    // Linking to a span of text a `use` copies, which keeps its id in
    // usvg's tree: 300 took 10.5 s.
    let svg = svg_of(&format!(
        r##"<metadata><text id="t"><tspan id="r" filter="{}">a</tspan></text></metadata><use href="#t"/><filter id="f">{}</filter>"##,
        "url(#n) ".repeat(200_000),
        r##"<feImage href="#r"/>"##.repeat(300),
    ));
    assert_eq!(
        within(2.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn a_doctype_is_read_before_roxmltree_runs() {
    // A quote in a comment of the internal subset had hidden 50,000
    // attributes on one element: 14.1 s.
    let attributes: String = (0..50_000).map(|at| format!(r#" a{at}="""#)).collect();
    let quoted = format!(
        r#"<!DOCTYPE svg [ <!-- ' --> ]><svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"><g{attributes}/></svg>"#
    );
    assert_eq!(
        within(2.0, quoted),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn every_reference_to_an_entity_parses_its_markup_again() {
    // An entity's 15,000 attributes are compared again at each of four
    // references, behind a comment that lends the document credit.
    let attributes: String = (0..15_000).map(|at| format!(" a{at}=''")).collect();
    let entity = format!(
        r#"<!DOCTYPE svg [<!ENTITY e "<g{attributes}/>">]><svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"><!--{}-->&e;&e;&e;&e;</svg>"#,
        "x".repeat(2 << 20)
    );
    assert_eq!(
        within(2.0, entity),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn every_prefix_is_looked_up_among_every_namespace_in_scope() {
    // 80,000 prefixed elements under 20,000 namespaces declared over 40
    // levels: 24.8 s.
    let mut nested = String::new();
    for level in 0..40 {
        nested += "<g";
        for at in 0..500 {
            nested += &format!(r#" xmlns:n{}="u""#, level * 500 + at);
        }
        nested += ">";
    }
    nested += &"<n0:x/>".repeat(80_000);
    nested += &"</g>".repeat(40);
    assert_eq!(
        within(2.0, svg_of(&nested)),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn namespace_lists_are_held_while_usvg_converts() {
    // 700 nested elements that each declare a namespace hold 2 MB of
    // roxmltree's lists, beside copies of a rect that the survey prices.
    let chain = |colon: &str, copies: usize| {
        let open: String = (0..700)
            .map(|level| format!(r#"<g xmlns{colon}n{level}="u">"#))
            .collect();
        let close = "</g>".repeat(700);
        svg_of(&format!(
            r##"{open}{close}<g id="l0"><rect width="1" height="1"/></g><g id="l1">{}</g><g id="l2">{}</g><g id="l3">{}</g>"##,
            r##"<use href="#l0"/>"##.repeat(10),
            r##"<use href="#l1"/>"##.repeat(10),
            r##"<use href="#l2"/>"##.repeat(copies)
        ))
    };
    // The same text with no namespaces declared, as many copies as it
    // opens with, then with the namespaces those copies no longer fit.
    let opens = |copies| open(&chain("_", copies)).is_ok();
    let (mut fits, mut over) = (1, 2);
    while opens(over) {
        (fits, over) = (over, over * 2);
    }
    while over - fits > 1 {
        let middle = (fits + over) / 2;
        if opens(middle) {
            fits = middle;
        } else {
            over = middle;
        }
    }
    assert!(matches!(
        open(&chain("_", over)),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    ));
    assert!(matches!(
        open(&chain(":", fits)),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    ));
}

/// `svg_of` with `body` after a comment that gives the document the most
/// credit.
fn padded(body: &str) -> String {
    svg_of(&format!("<!--{}-->{body}", "x".repeat(14 << 20)))
}

/// [`padded`] on a canvas 1,000 rows tall, whose one band's window holds a
/// layer of its height uncut.
fn padded_tall(body: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="1000"><!--{}-->{body}</svg>"#,
        "x".repeat(14 << 20)
    )
}

/// `body` within `depth` nested groups.
fn deep(depth: usize, body: &str) -> String {
    format!("{}{body}{}", "<g>".repeat(depth), "</g>".repeat(depth))
}

/// Asserts `svg` is refused as taking too long, quickly.
fn refused_in_time(svg: String) {
    assert_eq!(
        within(5.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn a_list_is_priced_for_the_size_a_use_gives() {
    // A mask converted first at no size kept its price for 100 copies of
    // an `svg` a `use` sizes, where each of its 1,000 nested viewports is
    // clipped: 10.9 s.
    refused_in_time(padded(&format!(
        r##"<defs><mask id="m">{}</mask><svg id="s"><rect width="1" height="1" mask="url(#m)"/></svg></defs><rect width="1" height="1" mask="url(#m)"/>{}"##,
        r#"<svg viewBox="0 0 1 1"/>"#.repeat(1000),
        r##"<use href="#s" width="1" height="1"/>"##.repeat(100)
    )));
}

#[test]
fn stops_with_equal_offsets_are_removed_one_by_one_at_every_conversion() {
    // A gradient that comes out a color is never cached, and usvg removes
    // the middle of three equal offsets one by one, moving every stop
    // after: 80,000 stops for 100 `use` elements took 21.2 s, and 8,000
    // for 3,000 took 7.5 s.
    refused_in_time(padded(&format!(
        r##"<defs><radialGradient id="g" r="0">{}</radialGradient><g id="e"/></defs>{}"##,
        r#"<stop offset="0"/>"#.repeat(80_000),
        r##"<use href="#e" fill="url(#g)"/>"##.repeat(100)
    )));
    refused_in_time(svg_of(&format!(
        r##"<defs><radialGradient id="g" r="0">{}</radialGradient><g id="e"/></defs>{}"##,
        "<stop/>".repeat(8_000),
        r##"<use href="#e" fill="url(#g)"/>"##.repeat(3_000)
    )));
}

#[test]
fn lengths_in_em_are_resolved_through_every_ancestor() {
    // usvg finds the font size of every length in `em` through every
    // ancestor: 2,000 rects 900 groups deep under a dash list of 100 took
    // 6.7 s, and 150 texts there placed by 2,000 positions each 9.3 s.
    refused_in_time(svg_of(&deep(
        900,
        &format!(
            r#"<g stroke="red" stroke-dasharray="{}">{}</g>"#,
            "1em ".repeat(100),
            r#"<rect width="1" height="1"/>"#.repeat(2000)
        ),
    )));
    refused_in_time(svg_of(&deep(
        900,
        &format!(r#"<text x="{}">aaaaaaaaaa</text>"#, "1em ".repeat(2000)).repeat(150),
    )));
}

#[test]
fn baseline_shifts_are_resolved_through_every_ancestor_for_each_text_node() {
    // For each text node, usvg resolves the font size of every shift in
    // `em` or a percentage around it within the text through every
    // ancestor: 2,000 one-glyph chunks under 400 shifted spans, 500 groups
    // deep, took 21.2 s, and in pixels 1.0 s.
    let text = |shift: &str| {
        svg_of(&deep(
            500,
            &format!(
                "<text>{}{}{}</text>",
                format!(r#"<tspan baseline-shift="{shift}">"#).repeat(400),
                r#"<tspan x="0">a</tspan>"#.repeat(2000),
                "</tspan>".repeat(400)
            ),
        ))
    };
    refused_in_time(text("1em"));
    assert!(matches!(within(5.0, text("1")), Some(Ok(()))));
}

#[test]
fn inherit_is_looked_up_through_every_ancestor_of_every_copy() {
    // usvg looks an `inherit` up through every ancestor as it builds each
    // copy: 300 copies, 900 groups deep, of 100 rects inheriting 20
    // properties each took 13.3 s, the first of them at the top or not.
    for first in ["", r##"<use href="#t"/>"##] {
        refused_in_time(padded(&format!(
            r##"<defs>{}</defs>{first}{}"##,
            deep(
                900,
                &format!(
                    r#"<g id="t">{}</g>"#,
                    format!(r#"<rect width="1" height="1" {}/>"#, INHERITS).repeat(100)
                )
            ),
            deep(900, &r##"<use href="#t"/>"##.repeat(300))
        )));
    }
}

#[test]
fn every_element_looks_up_what_it_inherits_through_every_ancestor() {
    // 50,000 rects 900 groups deep took 9.4 s.
    refused_in_time(padded(&deep(
        900,
        &r#"<rect width="1" height="1"/>"#.repeat(50_000),
    )));
}

/// Twenty presentation attributes declared `inherit`.
const INHERITS: &str = r#"fill="inherit" stroke="inherit" stroke-width="inherit" opacity="inherit" visibility="inherit" font-size="inherit" font-family="inherit" stroke-linecap="inherit" stroke-linejoin="inherit" stroke-miterlimit="inherit" fill-opacity="inherit" stroke-opacity="inherit" fill-rule="inherit" clip-rule="inherit" color="inherit" display="inherit" letter-spacing="inherit" word-spacing="inherit" text-anchor="inherit" writing-mode="inherit""#;

#[test]
fn a_pattern_cycle_through_an_inherited_paint_in_a_copy_is_broken() {
    // The copied rect inherits its fill from the group around the `use`,
    // within the pattern, which usvg's pass reads there and breaks.
    let svg = svg_of(
        r##"<defs><g fill="red"><rect id="r" fill="inherit"/></g><pattern id="p"><g fill="url(#p)"><use href="#r"/></g></pattern></defs><rect fill="url(#p)"/>"##,
    );
    assert_eq!(within(3.0, svg), Some(Ok(())));
}

#[test]
fn percentages_resolve_against_the_viewport_they_lie_in() {
    // A nested `svg` sized as a percentage of its parent, a symbol a `use`
    // sizes, and an `svg` sized in its own `em`: each viewport makes the
    // rounded corners of 20 rects arcs of 1e27, which usvg spends 220 ms
    // converting to curves and the renderer refuses only after another
    // 180 ms.
    let rects = r#"<rect width="100%" height="100%" rx="50%"/>"#.repeat(20);
    for svg in [
        svg_of(&format!(
            r#"<svg width="1e28%" height="100%">{rects}</svg>"#
        )),
        svg_of(&format!(
            r##"<defs><symbol id="s">{rects}</symbol></defs><use width="1e27" height="10" href="#s"/>"##
        )),
        svg_of(&format!(
            r#"<svg font-size="1e20" width="1e7em" height="100%">{rects}</svg>"#
        )),
    ] {
        assert_eq!(
            within(1.0, svg),
            Some(Err(ProviderError::LimitExceeded(Limit::Memory)))
        );
    }
}

#[test]
fn a_cached_paint_keeps_the_heaviest_context_paint_whatever_converts_it_first() {
    // usvg converts the group's children before its mask, so the copy
    // caches `#p2` holding `#p1`'s 400 rects before the mask's 400 rects
    // each take a copy of it: 160,000 elements. Priced in the survey's
    // order, the mask came first, while no context paint was known.
    let rects = |count: usize, fill: &str| format!(r#"<rect fill="{fill}"/>"#).repeat(count);
    let svg = svg_of(&format!(
        r##"<defs><pattern id="p1">{}</pattern><pattern id="p2"><rect fill="context-fill"/></pattern><mask id="m">{}</mask><g id="g"><rect fill="url(#p2)"/></g></defs><g mask="url(#m)"><use href="#g" fill="url(#p1)"/></g>"##,
        rects(400, "black"),
        rects(400, "url(#p2)"),
    ));
    assert_eq!(
        within(1.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Memory)))
    );
}

#[test]
fn a_copy_reused_shallower_still_counts_its_walks_for_every_level_deeper() {
    // The leaf is priced first 20 groups down, then copied 2 groups down
    // into the middle, which 45 copies take 900 groups down: 45,000 rects
    // whose every attribute in `em` usvg resolves through 900 ancestors.
    let leaf = r#"<rect width="1em" height="1em"/>"#.repeat(50);
    let mid = r##"<use href="#leaf"/>"##.repeat(20);
    refused_in_time(svg_of(&format!(
        r##"{}<defs><g id="leaf">{leaf}</g><g id="mid">{mid}</g></defs>{}{}"##,
        deep(20, r##"<use href="#leaf"/>"##),
        deep(2, r##"<use href="#mid"/>"##),
        deep(900, &r##"<use href="#mid"/>"##.repeat(45)),
    )));
}

#[test]
fn coordinates_far_beyond_any_canvas_render_without_overflowing() {
    // Edges past `i64`, a filter region past `i32` and a pattern tile past
    // `u32` overflowed the plan's arithmetic.
    let path = r#"<path d="M0 0 L1e20 0 L1e20 10 Z" fill="black"/>"#;
    let documents = [
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">{path}</svg>"#),
        svg_of(r#"<path d="M0 0 L1e20 0 L1e20 10 Z" filter="blur(1)"/>"#),
        svg_of(
            r##"<pattern id="p" width="1e20" height="1e20" patternUnits="userSpaceOnUse"><rect width="1" height="1"/></pattern><rect width="10" height="10" fill="url(#p)"/>"##,
        ),
    ];
    assert_eq!(documents[0].len(), 117);
    for svg in documents {
        let mut session = open(&svg).unwrap();
        match render(session.as_mut(), DecodeTarget::Full) {
            Ok(_) | Err(ProviderError::LimitExceeded(_)) => {}
            Err(error) => panic!("{error:?}"),
        }
    }
}

#[test]
fn a_dash_list_is_counted_for_every_partial_period() {
    // 5,000 tiny dashes before one long one: each of 600 contours ends
    // within the first period, after all 5,000 short dashes, 278 MiB.
    let dashes = format!("{}1e10 1e10", "0.0001 0.0001 ".repeat(5000));
    let contours: String = (0..600).map(|row| format!("M0 {row} L1 {row} ")).collect();
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1000" height="1000"><path d="{contours}" stroke="black" stroke-dasharray="{dashes}"/></svg>"#
    );
    let mut session = open(&svg).unwrap();
    assert_eq!(
        render(session.as_mut(), DecodeTarget::Full).map(|_| ()),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
}

#[test]
fn every_text_node_resolves_its_span_through_every_ancestor() {
    // usvg resolves a span for each of 9,500 text nodes through 900
    // ancestors: 3.5 s, 10 s measured elsewhere.
    refused_in_time(svg_of(&deep(
        900,
        &format!("<text>{}</text>", "a<!-- -->".repeat(9500)),
    )));
}

#[test]
fn filter_functions_resolve_their_lengths_through_every_ancestor() {
    // Each of 200 rects inherits a list of 500 shadows, before a value
    // that fails, whose every length in `em` usvg resolves through 900
    // ancestors: 11 s measured.
    let list = format!("{}bad()", "drop-shadow(1em 1em 1em) ".repeat(500));
    refused_in_time(svg_of(&deep(
        900,
        &format!(
            r#"<g filter="{list}">{}</g>"#,
            r#"<rect filter="inherit"/>"#.repeat(200)
        ),
    )));
}

#[test]
fn a_rule_is_read_for_its_walks_once_however_many_elements_it_matches() {
    // Scanning a 10 MB declaration for lengths in `em` for each of 10,000
    // rects it matches would read 100 GB before the copies were refused.
    let svg = svg_of(&format!(
        "<style>rect {{ x-long: {} }}</style>{}",
        "a".repeat(10 << 20),
        "<rect/>".repeat(10_000)
    ));
    assert_eq!(
        within(2.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Memory)))
    );
}

/// Opens `svg` and renders it whole.
fn opened_and_rendered(svg: &str) -> Result<(), ProviderError> {
    let mut session = open(svg)?;
    render(session.as_mut(), DecodeTarget::Full).map(|_| ())
}

/// Filters whose values resvg computes past `i32` or into infinities.
fn extreme_filters() -> Vec<String> {
    let filtered = |filter: &str, primitive: &str| {
        svg_of(&format!(
            r##"<filter id="f" {filter}>{primitive}</filter><rect width="10" height="10" fill="white" filter="url(#f)"/>"##
        ))
    };
    let user = r#"filterUnits="userSpaceOnUse" primitiveUnits="userSpaceOnUse" x="-1000" y="0" width="2000" height="10""#;
    let far = r#"filterUnits="userSpaceOnUse" x="-1500000000" y="0" width="1000" height="10""#;
    let documents = [
        // Two filters far apart join into a layer past `i32`.
        svg_of(&format!(
            r##"<filter id="a" {far}><feFlood/></filter><filter id="b" filterUnits="userSpaceOnUse" x="1500000000" y="0" width="1000" height="10"><feFlood/></filter><rect width="1" height="1" filter="url(#a) url(#b)"/>"##
        )),
        // A subregion moved to the region's origin.
        filtered(
            user,
            r#"<feFlood x="2147483008" y="0" width="512" height="10"/>"#,
        ),
        filtered("", r#"<feGaussianBlur stdDeviation="1e20"/>"#),
        filtered("", r#"<feMorphology radius="3e9"/>"#),
        filtered("", r#"<feOffset dx="3e9"/>"#),
        filtered("", r#"<feTurbulence seed="-2147483648"/>"#),
        filtered(
            "",
            r#"<feTurbulence baseFrequency="0.1" numOctaves="35" stitchTiles="stitch"/>"#,
        ),
        filtered("", r#"<feTurbulence baseFrequency="1e10"/>"#),
        filtered(
            "",
            r#"<feComponentTransfer><feFuncR type="gamma" exponent="-1"/></feComponentTransfer>"#,
        ),
        filtered(
            "",
            r#"<feComponentTransfer><feFuncA type="linear" slope="3e38" intercept="3e38"/></feComponentTransfer>"#,
        ),
        filtered(
            "",
            r#"<feColorMatrix values="3e38 3e38 0 0 0 0 1 0 0 0 0 0 1 0 0 0 0 0 1 0"/>"#,
        ),
        filtered(
            "",
            r#"<feComposite in2="SourceGraphic" operator="arithmetic" k1="3e38" k2="3e38"/>"#,
        ),
        filtered(
            "",
            r#"<feConvolveMatrix order="3" kernelMatrix="1 1 1 1 1 1 1 1 1" divisor="1e-38"/>"#,
        ),
        // A kernel summed past `f32` before it is divided.
        filtered(
            "",
            r#"<feConvolveMatrix order="3" kernelMatrix="3e38 3e38 0 0 0 0 0 0 0" divisor="10"/>"#,
        ),
        // A value of a discrete function, and an angle, past `f32`.
        filtered(
            "",
            r#"<feComponentTransfer><feFuncR type="discrete" tableValues="1e39"/></feComponentTransfer>"#,
        ),
        filtered("", r#"<feColorMatrix type="hueRotate" values="1e39"/>"#),
        // A surface scale resvg squares unscaled, though the view box
        // shrinks it to 10^4 pixels.
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10" viewBox="0 0 1e35 1e35"><filter id="f"><feDiffuseLighting surfaceScale="1e38"><feDistantLight/></feDiffuseLighting></filter><rect x="2e34" y="2e34" width="6e34" height="6e34" fill="white" filter="url(#f)"/></svg>"##.into(),
        filtered(
            "",
            r#"<feDiffuseLighting diffuseConstant="3e38"><feDistantLight elevation="90"/></feDiffuseLighting>"#,
        ),
        // A cosine of a steep edge raised to a fraction.
        filtered(
            r#"filterUnits="userSpaceOnUse" x="0" y="0" width="10" height="10""#,
            r#"<feSpecularLighting surfaceScale="100" specularExponent="1.5"><feDistantLight elevation="0"/></feSpecularLighting>"#,
        ),
        filtered(
            "",
            r#"<feDiffuseLighting><feDistantLight azimuth="1e39"/></feDiffuseLighting>"#,
        ),
        // Lights mapped past `f32`.
        scaled(r#"<feDiffuseLighting><fePointLight x="3e38" y="0" z="1"/></feDiffuseLighting>"#),
        scaled(
            r#"<feSpecularLighting><feSpotLight x="0" y="0" z="1" pointsAtX="3e38"/></feSpecularLighting>"#,
        ),
        scaled(r#"<feSpecularLighting><feSpotLight x="3e38" y="0" z="1"/></feSpecularLighting>"#),
        // Turbulence under a scale smaller than `f32::EPSILON`, which
        // resvg still draws, and a seed whose lattice holds a gradient of
        // no length.
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10" viewBox="0 0 1e11 1e11"><filter id="f"><feTurbulence baseFrequency="0.1"/></filter><rect width="1e11" height="1e11" filter="url(#f)"/></svg>"##.into(),
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="300" height="300"><filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="300" height="300"><feTurbulence baseFrequency="1" numOctaves="4" seed="346"/></filter><rect width="300" height="300" filter="url(#f)"/></svg>"##.into(),
    ];
    documents.into()
}

/// `primitive` filtering a white rect drawn at twice its size.
fn scaled(primitive: &str) -> String {
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 10 10"><filter id="f">{primitive}</filter><rect width="10" height="10" fill="white" filter="url(#f)"/></svg>"##
    )
}

#[test]
fn filter_values_past_what_resvg_computes_are_refused_not_panicked_on() {
    for svg in extreme_filters() {
        match opened_and_rendered(&svg) {
            Ok(()) | Err(ProviderError::LimitExceeded(_)) => {}
            Err(error) => panic!("{error:?} for {svg}"),
        }
    }
}

#[test]
fn every_dash_holds_the_outline_of_its_caps() {
    // Each of 120,000 dashes is cut with two round caps 10,000 pixels
    // wide, 68 verbs, though none is drawn: 279 MiB.
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><path d="M0 -50000 L240000 -50000" stroke="black" stroke-width="10000" stroke-linecap="round" stroke-dasharray="1 1"/></svg>"#;
    assert_eq!(
        opened_and_rendered(svg),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
}

#[test]
fn an_fe_image_fits_its_layers_to_its_region() {
    // 50 translucent groups each take a layer of the 1,000 by 1,000 region
    // the filter renders the image into, on a canvas of one pixel: 195 MiB.
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"><defs><g id="k">{}<rect width="1000" height="1000"/>{}</g></defs><filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="1000" height="1000"><feImage href="#k"/></filter><rect width="1" height="1" filter="url(#f)"/></svg>"##,
        r#"<g opacity="0.5">"#.repeat(50),
        "</g>".repeat(50)
    );
    assert_eq!(
        opened_and_rendered(&svg),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
}

#[test]
fn a_wrapping_kernel_counts_every_step_back_into_the_region() {
    // A region one pixel wide wraps each of 40,000 cells left of it back a
    // pixel at a time: past 15 s.
    let kernel = ["0"; 40_000].join(" ");
    let svg = svg_of(&format!(
        r##"<filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="1" height="40"><feConvolveMatrix order="40000 1" targetX="39999" edgeMode="wrap" kernelMatrix="{kernel}"/></filter><rect width="1" height="40" filter="url(#f)"/>"##
    ));
    let start = std::time::Instant::now();
    assert_eq!(
        opened_and_rendered(&svg),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
    assert!(start.elapsed().as_secs_f64() < 2.0);
}

#[test]
fn the_root_viewport_takes_its_own_percentages_and_em() {
    // Without a view box, the root resolves a percentage against usvg's
    // default 100 and `em` against its own font size: 40 rounded rects as
    // wide as 10^30 made usvg hold 171.92 MiB against a 16 MiB credit.
    let rects = r#"<rect width="100%" height="100%" rx="50%" ry="50%"/>"#.repeat(40);
    for root in [
        r#"width="1e30%" height="1e30%""#,
        r#"font-size="1e28" width="100em" height="100em""#,
    ] {
        let svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" {root}>{rects}</svg>"#);
        assert_eq!(
            within(2.0, svg),
            Some(Err(ProviderError::LimitExceeded(Limit::Memory)))
        );
    }
}

#[test]
fn a_percentage_past_the_survey_bound_is_refused_not_dropped() {
    // usvg resolves the height against the viewport's height of 100, 10^20
    // and finite, though against the larger side it would not be.
    let rects = r#"<rect width="100%" height="1e20%" rx="50%" ry="50%"/>"#.repeat(40);
    let svg = svg_of(&format!(r#"<svg width="1e30" height="100">{rects}</svg>"#));
    assert_eq!(
        within(2.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Memory)))
    );
}

#[test]
fn a_marker_shape_keeps_the_paint_a_cached_pattern_was_converted_with() {
    // The `use` caches `#p2` holding `#p1`'s 1,500 rects; each of the
    // marker's 101 copies takes a copy of it, whatever the path paints
    // with: 156 MiB.
    let svg = svg_of(&format!(
        r##"<defs><pattern id="p1">{}</pattern><pattern id="p2"><rect fill="context-fill"/></pattern><g id="u"><rect fill="url(#p2)"/></g><marker id="m"><rect fill="url(#p2)"/></marker></defs><use href="#u" fill="url(#p1)"/><path d="M0 0{}" fill="none" stroke="none" marker-mid="url(#m)"/>"##,
        "<rect/>".repeat(1500),
        " L1 1".repeat(100)
    ));
    assert_eq!(
        within(2.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Memory)))
    );
}

#[test]
fn a_tref_resolves_its_copied_text_through_every_ancestor() {
    // usvg makes each of 2,000 `tref` elements a span of one text node,
    // resolved through 950 ancestors and 150 baseline shifts: 9.987 s.
    let shifted = r#"<tspan baseline-shift="1em">"#.repeat(150);
    refused_in_time(svg_of(&format!(
        r##"<defs><text id="s">a</text></defs>{}"##,
        deep(
            800,
            &format!(
                "<text>{shifted}{}{}</text>",
                r##"<tref href="#s"/>"##.repeat(2000),
                "</tspan>".repeat(150)
            )
        )
    )));
}

#[test]
fn a_stop_inheriting_current_color_looks_for_it_through_every_ancestor() {
    // A gradient of no radius comes out a colour, never cached: for each
    // of 200 rects, each of its 2,000 stops inherits `currentColor` and
    // looks for the colour through 900 ancestors, past 15 s.
    let stops: String = (0..2000)
        .map(|stop| {
            format!(
                r#"<stop offset="{}" stop-color="inherit"/>"#,
                f64::from(stop) / 2000.0
            )
        })
        .collect();
    refused_in_time(svg_of(&format!(
        "{}{}",
        deep(
            900,
            &format!(
                r#"<radialGradient id="g" r="0" stop-color="currentColor">{stops}</radialGradient>"#
            )
        ),
        r##"<rect width="1" height="1" fill="url(#g)"/>"##.repeat(200)
    )));
}

/// Opens and renders `svg` whole, or gives up after `seconds`.
fn rendered_within(seconds: f64, svg: String) -> Option<Result<(), ProviderError>> {
    let start = std::time::Instant::now();
    let rendering = std::thread::spawn(move || opened_and_rendered(&svg));
    while !rendering.is_finished() {
        if start.elapsed().as_secs_f64() > seconds {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    Some(
        rendering
            .join()
            .unwrap_or(Err(ProviderError::Corrupt("panicked".into()))),
    )
}

#[test]
fn a_filter_asserting_its_inputs_size_never_reads_a_layer_of_another() {
    // Lighting reads the layer resvg fits to its window, or joins of its
    // filters' regions, and asserts it is its own region's size: across
    // the 10 pixel target's window, below a lone band's, in an
    // `feImage`'s region, in a pattern's tile, and beside a taller filter.
    let lit = r#"<feDiffuseLighting><feDistantLight/></feDiffuseLighting>"#;
    let filter = |width: u32, height: u32| {
        format!(
            r#"<filter id="l" filterUnits="userSpaceOnUse" x="0" y="0" width="{width}" height="{height}">{lit}</filter>"#
        )
    };
    let documents = [
        svg_of(&format!(
            r##"{}<rect width="10" height="10" filter="url(#l)"/>"##,
            filter(100, 10)
        )),
        svg_of(&format!(
            r##"{}<rect width="10" height="10" filter="url(#l)"/>"##,
            filter(10, 100)
        )),
        svg_of(&format!(
            r##"<defs>{}<g id="k"><rect width="100" height="100" filter="url(#l)"/></g></defs><filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="10" height="10"><feImage href="#k"/></filter><rect width="10" height="10" filter="url(#f)"/>"##,
            filter(100, 100)
        )),
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="100"><defs>{}</defs><pattern id="p" width="100" height="10" patternUnits="userSpaceOnUse"><rect width="100" height="10" filter="url(#l)"/></pattern><rect width="10" height="10" fill="url(#p)"/></svg>"##,
            filter(100, 10)
        ),
        svg_of(&format!(
            r##"<filter id="a" filterUnits="userSpaceOnUse" x="0" y="0" width="10" height="20"><feFlood/></filter>{}<rect width="10" height="10" filter="url(#a) url(#l)"/>"##,
            filter(10, 10)
        )),
    ];
    for svg in documents {
        assert_eq!(
            opened_and_rendered(&svg),
            Err(ProviderError::LimitExceeded(Limit::Memory)),
            "{svg}"
        );
    }
    // Arithmetic over floods reads only results the region's size.
    let floods = svg_of(
        r##"<filter id="a" filterUnits="userSpaceOnUse" x="0" y="0" width="10" height="20"><feFlood/></filter><filter id="l" filterUnits="userSpaceOnUse" x="0" y="0" width="10" height="10"><feFlood result="a"/><feComposite in="a" in2="a" operator="arithmetic" k2="1"/></filter><rect width="10" height="10" filter="url(#a) url(#l)"/>"##,
    );
    assert_eq!(opened_and_rendered(&floods), Ok(()));
}

#[test]
fn a_kernel_order_past_u32_is_refused_before_usvg_multiplies_it() {
    // usvg multiplies the order's sides in `u32`: a panic in a debug
    // build, and in a release one a wrapped product that admits a matrix
    // shorter than resvg reads.
    for order in ["65536 65536", "65536 65537"] {
        let svg = svg_of(&format!(
            r##"<filter id="f"><feConvolveMatrix order="{order}"/></filter><rect width="10" height="10" filter="url(#f)"/>"##
        ));
        assert_eq!(
            open(&svg).map(|_| ()),
            Err(ProviderError::LimitExceeded(Limit::Memory)),
            "{order}"
        );
    }
    // A side that is not positive leaves usvg's 3 by 3.
    let three = svg_of(
        r##"<filter id="f"><feConvolveMatrix order="-65536 65536"/></filter><rect width="10" height="10" filter="url(#f)"/>"##,
    );
    assert_eq!(opened_and_rendered(&three), Ok(()));
}

#[test]
fn a_region_of_the_bounding_box_past_f32_is_refused_before_usvg_builds_it() {
    let refused = [
        // A width past `f32` times the box's.
        r##"<filter id="f" width="3e38"><feFlood/></filter><rect width="10" height="10" filter="url(#f)"/>"##,
        // A thousandth of a pixel added to a million leaves it there.
        r##"<filter id="f" width="0.001"><feFlood/></filter><rect x="1000000" width="1" height="1" filter="url(#f)"/>"##,
        r##"<filter id="f" width="0.001"><feFlood/></filter><g filter="url(#f)"><rect x="1000000" width="1" height="1"/></g>"##,
        // A subregion past `f32` times the region's.
        r##"<filter id="f" primitiveUnits="objectBoundingBox"><feOffset width="3e38"/></filter><rect width="10" height="10" filter="url(#f)"/>"##,
        r##"<filter id="f" filterUnits="userSpaceOnUse" primitiveUnits="objectBoundingBox" x="0" y="0" width="10" height="10"><feFlood width="3e38"/></filter><rect width="10" height="10" filter="url(#f)"/>"##,
        // A function's region around a box near `f32`'s end, in place and
        // through a copy.
        r##"<rect x="-3e38" width="3e38" height="10" filter="blur(1)"/>"##,
        r##"<defs><rect id="r" x="-3e38" width="3e38" height="10"/></defs><filter id="f"><feFlood/></filter><g filter="url(#f)"><use href="#r"/></g>"##,
    ];
    for body in refused {
        assert_eq!(
            open(&svg_of(body)).map(|_| ()),
            Err(ProviderError::LimitExceeded(Limit::Memory)),
            "{body}"
        );
    }
    let drawn = [
        r##"<filter id="f"><feFlood/></filter><rect width="10" height="10" filter="url(#f)"/>"##,
        r##"<filter id="f" x="0.25" width="0.5"><feFlood/></filter><rect width="10" height="10" filter="url(#f)"/>"##,
        r##"<filter id="f"><feFlood/></filter><g filter="url(#f)"><rect width="10" height="10"/><circle r="3"/></g>"##,
        r##"<filter id="f"><feFlood/></filter><text filter="url(#f)">hi</text>"##,
        r##"<rect width="10" height="10" filter="blur(1)"/>"##,
    ];
    for body in drawn {
        assert_eq!(opened_and_rendered(&svg_of(body)), Ok(()), "{body}");
    }
}

#[test]
fn a_wrapping_kernel_counts_its_steps_over_the_layer_it_reads() {
    // The layer a 10,000 column region reads on a one pixel target is
    // five columns wide, so each of 40,000 cells left of it wraps back
    // five pixels at a time: 18 s.
    let kernel = ["0"; 40_000].join(" ");
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="40"><filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="10000" height="40"><feConvolveMatrix order="40000 1" targetX="39999" edgeMode="wrap" kernelMatrix="{kernel}"/></filter><rect width="1" height="40" filter="url(#f)"/></svg>"##
    );
    assert_eq!(
        rendered_within(5.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn an_fe_image_prices_its_content_where_its_subregion_moves_it() {
    // 100 rects of a 4,096-stop gradient lie left of the region until the
    // subregion moves them 5,000 pixels into it: past 30 s. The layer
    // holding the `feImage` lies whole in the band's window.
    let stops: String = (0..4096)
        .map(|stop| {
            format!(
                r#"<stop offset="{}" stop-color="{}"/>"#,
                f64::from(stop) / 4096.0,
                if stop % 2 == 0 { "red" } else { "blue" }
            )
        })
        .collect();
    let svg = padded_tall(&format!(
        r##"<defs><linearGradient id="g">{stops}</linearGradient><g id="k">{}</g></defs><filter id="f" filterUnits="userSpaceOnUse" primitiveUnits="userSpaceOnUse" x="0" y="0" width="1000" height="1000"><feImage href="#k" x="5000" y="0" width="1000" height="1000"/></filter><rect width="1" height="1" filter="url(#f)"/>"##,
        r##"<rect x="-5000" width="1000" height="1000" fill="url(#g)"/>"##.repeat(100)
    ));
    assert_eq!(
        rendered_within(10.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn a_pattern_in_an_fe_image_fits_its_layers_to_the_region() {
    // Each of 3,000 translucent layers in the pattern's tile holds the
    // region's 100,000 columns, not the five of the one column band's
    // window: past 30 s.
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1" height="10"><!--{}--><defs><pattern id="p" width="100000" height="10" patternUnits="userSpaceOnUse">{}</pattern><g id="k"><rect width="100000" height="10" fill="url(#p)"/></g></defs><filter id="f" filterUnits="userSpaceOnUse" x="0" y="0" width="100000" height="10"><feImage href="#k"/></filter><rect width="1" height="10" filter="url(#f)"/></svg>"##,
        "x".repeat(14 << 20),
        r##"<g opacity="0.5"><rect width="100000" height="10" fill="red"/></g>"##.repeat(3000)
    );
    assert_eq!(
        rendered_within(10.0, svg),
        Some(Err(ProviderError::LimitExceeded(Limit::Deadline)))
    );
}

#[test]
fn an_inexact_shape_past_f32_is_refused_not_dropped() {
    // The rect's width is 100% of the viewport's width, 10^36, which the
    // survey reads as its height, 10^38: so its right edge, and its arcs,
    // lie past `f32` though usvg's lie within it, and divide into 1.3
    // million cubics: 49 MiB from 142 bytes.
    let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="1e36" height="1e38"><rect x="3e38" y="0" width="100%" height="1e36" rx="50%"/></svg>"#;
    assert_eq!(
        within(2.0, svg.into()),
        Some(Err(ProviderError::LimitExceeded(Limit::Memory)))
    );
}

#[test]
fn a_tref_reads_its_copied_text_once() {
    // 20,000 `tref` elements name a group of 20,000 elements without
    // text, which the survey read again for each: 12.7 s.
    refused_in_time(padded(&format!(
        r##"<defs><g id="s">{}</g></defs><text>{}</text>"##,
        "<g/>".repeat(20_000),
        r##"<tref href="#s"/>"##.repeat(20_000)
    )));
}

/// Asserts `svg` is refused for memory, by the default provider or with
/// the system's fonts.
fn refused_for_memory(svg: &str, fonts: SvgFonts) {
    let opened = SvgProvider::new(fonts)
        .open(Box::new(Bytes(svg.as_bytes().to_vec())))
        .and_then(|mut session| render(session.as_mut(), DecodeTarget::Full).map(|_| ()));
    assert_eq!(
        opened,
        Err(ProviderError::LimitExceeded(Limit::Memory)),
        "{svg}"
    );
}

#[test]
fn a_box_past_f32_through_a_viewport_marker_or_text_is_refused() {
    // usvg's box for each reaches past `f32` beside the region's 2.5
    // boxes: a nested `svg` around content, a `symbol` a `use` copies, a
    // nested `svg` filtered itself, a marked path, and text.
    let flood = r#"<filter id="f"><feFlood/></filter>"#;
    let far = r#"<rect x="-3e38" width="3e38" height="10"/>"#;
    let documents = [
        format!(r##"{flood}<g filter="url(#f)"><svg>{far}</svg></g>"##),
        format!(r##"<defs><symbol id="s">{far}</symbol></defs>{flood}<use href="#s" filter="url(#f)"/>"##),
        format!(r##"<svg filter="blur(1)">{far}</svg>"##),
        r##"<defs><marker id="m"><rect width="1" height="1"/></marker></defs><path d="M-3e38 0 L0 10" marker-start="url(#m)" filter="blur(1)"/>"##.into(),
    ];
    for body in documents {
        refused_for_memory(&svg_of(&body), SvgFonts::None);
    }
    refused_for_memory(
        &svg_of(r##"<text x="-3e38" font-size="3e38" filter="blur(1)">a</text>"##),
        SvgFonts::System,
    );
    // Within `f32`, each draws.
    let near = r#"<rect width="10" height="10"/>"#;
    for body in [
        format!(r##"{flood}<g filter="url(#f)"><svg viewBox="0 0 5 5">{near}</svg></g>"##),
        format!(r##"<defs><symbol id="s">{near}</symbol></defs>{flood}<use href="#s" filter="url(#f)"/>"##),
        r##"<defs><marker id="m"><rect width="1" height="1"/></marker></defs><path d="M0 0 L10 10" stroke="black" marker-start="url(#m)" filter="blur(1)"/>"##.into(),
        r##"<text x="1" y="8" filter="blur(1)">a</text>"##.into(),
    ] {
        assert_eq!(opened_and_rendered(&svg_of(&body)), Ok(()), "{body}");
    }
}

#[test]
fn a_line_joins_its_groups_box_though_it_has_no_area() {
    // Two lines of no area make a box 3 * 10^38 wide.
    refused_for_memory(
        &svg_of(
            r##"<g filter="blur(1)"><line x1="-2e38" y1="0" x2="1e38" y2="0"/><line x1="0" y1="0" x2="0" y2="10"/></g>"##,
        ),
        SvgFonts::None,
    );
}

#[test]
fn a_filter_templates_lengths_in_em_take_the_template_s_font() {
    // 10 em of the template's 10^30 font, times a box 10^10 wide.
    refused_for_memory(
        &svg_of(
            r##"<g font-size="1e30"><filter id="t" width="10em"/></g><filter id="f" href="#t"><feFlood/></filter><rect width="1e10" height="10" filter="url(#f)"/>"##,
        ),
        SvgFonts::None,
    );
    assert_eq!(
        opened_and_rendered(&svg_of(
            r##"<g font-size="0.1"><filter id="t" width="20em"/></g><filter id="f" href="#t"><feFlood/></filter><rect width="10" height="10" filter="url(#f)"/>"##,
        )),
        Ok(())
    );
}

#[test]
fn values_usvg_unwraps_or_bounds_past_f32_are_refused_before_it_parses_them() {
    let one = r#"<rect width="1" height="1" fill="white"/>"#;
    let filtered = |primitive: &str| {
        format!(
            r##"<filter id="f">{primitive}</filter><rect width="10" height="10" filter="url(#f)"/>"##
        )
    };
    let documents = [
        // A mask's region, of the box and through the mask it names.
        format!(r##"<mask id="m">{one}</mask><rect x="-3e38" width="3e38" height="10" mask="url(#m)"/>"##),
        format!(r##"<mask id="m2" width="3e38">{one}</mask><mask id="m" mask="url(#m2)">{one}</mask><rect width="10" height="10" mask="url(#m)"/>"##),
        // A pattern's tile, filling, stroking, and as a copy's context.
        format!(r##"<pattern id="p" width="3e38" height="1">{one}</pattern><rect width="10" height="10" fill="url(#p)"/>"##),
        format!(r##"<pattern id="p" width="3e38" height="1">{one}</pattern><rect width="10" height="10" fill="none" stroke="url(#p)"/>"##),
        format!(r##"<pattern id="p" width="3e38" height="1">{one}</pattern><defs><rect id="r" width="10" height="10" fill="context-fill"/></defs><use href="#r" fill="url(#p)"/>"##),
        // A marker's view box fitted into a size past `f32`, or none.
        r##"<defs><marker id="m" viewBox="0 0 1 1" markerWidth="1e20" markerHeight="1"><rect width="1" height="1"/></marker></defs><path d="M0 0 L10 10" stroke="none" stroke-width="1e20" marker-start="url(#m)"/>"##.into(),
        r##"<defs><marker id="m" viewBox="0 0 1 1" markerWidth="1e-25" markerHeight="1"><rect width="1" height="1"/></marker></defs><path d="M0 0 L10 10" stroke="none" stroke-width="1e-25" marker-start="url(#m)"/>"##.into(),
        // Primitive values narrowing past `f32`.
        filtered(r#"<feMorphology radius="1e39"/>"#),
        filtered(r#"<feMorphology radius="0 1e39"/>"#),
        r##"<filter id="f" primitiveUnits="objectBoundingBox"><feMorphology radius="1e30"/></filter><rect width="1e10" height="10" filter="url(#f)"/>"##.into(),
        filtered(r#"<feTurbulence baseFrequency="1e39"/>"#),
        filtered(r#"<feColorMatrix type="saturate" values="1e39"/>"#),
        // A stop's offset.
        r##"<linearGradient id="g"><stop offset="1e39"/></linearGradient><rect width="10" height="10" fill="url(#g)"/>"##.into(),
    ];
    for body in documents {
        refused_for_memory(&svg_of(&body), SvgFonts::None);
    }
    refused_for_memory(
        &svg_of(&format!(
            r##"<pattern id="p" width="3e38" height="1">{one}</pattern><text y="8" fill="url(#p)">a</text>"##
        )),
        SvgFonts::System,
    );
    for body in [
        format!(r##"<mask id="m">{one}</mask><rect width="10" height="10" mask="url(#m)"/>"##),
        format!(r##"<pattern id="p" width="0.5" height="0.5">{one}</pattern><rect width="10" height="10" fill="url(#p)"/>"##),
        format!(r##"<pattern id="p" width="0.25" height="0.25">{one}</pattern><rect width="50%" height="50%" fill="url(#p)"/>"##),
        r##"<defs><marker id="m" viewBox="0 0 1 1"><rect width="1" height="1"/></marker></defs><path d="M0 0 L10 10" stroke="black" marker-start="url(#m)"/>"##.into(),
        filtered(r#"<feMorphology radius="-1e39 2"/>"#),
        filtered(r#"<feTurbulence baseFrequency="-1e39"/>"#),
        filtered(r#"<feColorMatrix type="saturate" values="0.5"/>"#),
    ] {
        assert_eq!(opened_and_rendered(&svg_of(&body)), Ok(()), "{body}");
    }
}

#[test]
fn a_layer_around_an_asserting_filter_in_a_tile_lies_whole_in_its_window() {
    // The group is cut at two rows above the one band, which moves the
    // lit layer's window below its top.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs><filter id="l" filterUnits="userSpaceOnUse" x="0" y="-45" width="10" height="10"><feDiffuseLighting><feDistantLight/></feDiffuseLighting></filter></defs><pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse"><g opacity="0.5"><rect y="-50" width="10" height="60"/><rect y="-45" width="10" height="10" filter="url(#l)"/></g></pattern><rect width="10" height="10" fill="url(#p)"/></svg>"##;
    refused_for_memory(svg, SvgFonts::None);
}

#[test]
fn a_layer_holding_an_fe_image_is_never_cut() {
    // Cut at two rows above the one band, the layer draws the `feImage`'s
    // content five rows higher than the plan fitted it: its lit layer
    // straddles the region's top.
    let lit = svg_of(
        r##"<defs><filter id="l" filterUnits="userSpaceOnUse" x="0" y="0" width="10" height="10"><feDiffuseLighting><feDistantLight/></feDiffuseLighting></filter><g id="k"><rect width="10" height="10" filter="url(#l)"/></g></defs><filter id="f" filterUnits="userSpaceOnUse" x="0" y="-25" width="10" height="60"><feImage href="#k"/></filter><rect width="10" height="10" filter="url(#f)"/>"##,
    );
    refused_for_memory(&lit, SvgFonts::None);
    // And 100 rects of a 4,096-stop gradient the plan put below the region
    // fill 1,000 of its rows: past 15 s.
    let stops: String = (0..4096)
        .map(|stop| {
            format!(
                r#"<stop offset="{}" stop-color="{}"/>"#,
                f64::from(stop) / 4096.0,
                if stop % 2 == 0 { "red" } else { "blue" }
            )
        })
        .collect();
    let gradient = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="1000" height="10"><!--{}--><defs><linearGradient id="g">{stops}</linearGradient><g id="k">{}</g></defs><filter id="f" filterUnits="userSpaceOnUse" primitiveUnits="userSpaceOnUse" x="0" y="-1000" width="1000" height="1020"><feImage href="#k"/></filter><rect width="1000" height="10" filter="url(#f)"/></svg>"##,
        "x".repeat(14 << 20),
        r##"<rect y="1000" width="1000" height="1000" fill="url(#g)"/>"##.repeat(100)
    );
    assert_eq!(
        rendered_within(10.0, gradient),
        Some(Err(ProviderError::LimitExceeded(Limit::Memory)))
    );
}

#[test]
fn an_fe_image_corner_rounds_after_the_layer_moves() {
    // At 10,000.3 the subregion's corner, 0.3 left, rounds to the layer's
    // own column before the move and one left of it after: the lit layer
    // then straddles the region's left edge.
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10020" height="10"><defs><filter id="l" filterUnits="userSpaceOnUse" x="0" y="0" width="10" height="10"><feDiffuseLighting><feDistantLight/></feDiffuseLighting></filter><g id="k"><rect width="10" height="10" filter="url(#l)"/></g></defs><filter id="f" filterUnits="userSpaceOnUse" primitiveUnits="userSpaceOnUse" x="0" y="0" width="10" height="10"><feImage href="#k" x="-0.3" y="0" width="10" height="10"/></filter><g transform="translate(10000.3 0)"><rect width="10" height="10" filter="url(#f)"/></g></svg>"##;
    refused_for_memory(svg, SvgFonts::None);
}

#[test]
fn a_light_s_height_scaled_in_f32_past_any_f32_is_refused() {
    // resvg squares a scale of 10^20 in `f32`, and zero times infinity is
    // not a number.
    for light in [r#"<fePointLight z="0"/>"#, r#"<feSpotLight z="0"/>"#] {
        let svg = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><filter id="f"><feDiffuseLighting>{light}</feDiffuseLighting></filter><g transform="scale(1e20)"><rect width="1e-19" height="1e-19" filter="url(#f)"/></g></svg>"##
        );
        refused_for_memory(&svg, SvgFonts::None);
    }
}

#[test]
fn a_symbol_s_own_filter_and_mask_take_the_box_of_its_content() {
    let far = r#"<rect x="-3e38" width="3e38" height="10"/>"#;
    for body in [
        format!(r##"<defs><symbol id="s" filter="blur(1)">{far}</symbol></defs><use href="#s"/>"##),
        format!(
            r##"<mask id="m"><rect width="1" height="1" fill="white"/></mask><defs><symbol id="s" mask="url(#m)">{far}</symbol></defs><use href="#s"/>"##
        ),
    ] {
        refused_for_memory(&svg_of(&body), SvgFonts::None);
    }
    let near = svg_of(
        r##"<defs><symbol id="s" filter="blur(1)"><rect width="10" height="10"/></symbol></defs><use href="#s"/>"##,
    );
    assert_eq!(opened_and_rendered(&near), Ok(()));
}

/// A `data:` URL of a PNG `width` by `height`.
fn png_url(width: u32, height: u32) -> String {
    format!("data:image/png;base64,{}", base64(&png(width, height, RED)))
}

#[test]
fn an_image_s_raster_is_fitted_within_f32_however_its_aspect_falls() {
    let documents = [
        // A side it does not give scaled by the raster's aspect, and a
        // view box sliced over the viewport, past `f32` around the region.
        format!(
            r#"<image width="1e35" href="{}" filter="blur(1)"/>"#,
            png_url(1, 2000)
        ),
        format!(
            r#"<image width="2e34" height="1" preserveAspectRatio="xMidYMid slice" href="{}" filter="blur(1)"/>"#,
            png_url(1, 10_000)
        ),
        // Sliced over 10^38, met within 10^-43, and placed at 10^8.
        format!(
            r#"<image width="1e38" height="1e38" preserveAspectRatio="xMidYMid slice" href="{}"/>"#,
            png_url(10, 1)
        ),
        format!(
            r#"<image width="1e-43" height="1e-43" href="{}"/>"#,
            png_url(1000, 1)
        ),
        format!(
            r#"<image x="1e8" width="100" height="10" href="{}"/>"#,
            png_url(1, 10)
        ),
        // An `feImage` slicing its raster over its subregion.
        format!(
            r##"<filter id="f" filterUnits="userSpaceOnUse" primitiveUnits="userSpaceOnUse" x="0" y="0" width="10" height="10"><feImage href="{}" width="1e38" height="1e38" preserveAspectRatio="xMidYMid slice"/></filter><rect width="10" height="10" filter="url(#f)"/>"##,
            png_url(10, 1)
        ),
    ];
    for body in documents {
        refused_for_memory(&svg_of(&body), SvgFonts::None);
    }
    for body in [
        format!(r#"<image width="4" height="4" href="{}"/>"#, png_url(2, 1)),
        format!(r#"<image width="4" href="{}"/>"#, png_url(2, 1)),
        format!(r#"<image href="{}" filter="blur(1)"/>"#, png_url(2, 1)),
    ] {
        assert_eq!(opened_and_rendered(&svg_of(&body)), Ok(()), "{body}");
    }
}

#[test]
fn a_copy_s_sizes_reach_the_viewports_within_it() {
    // The copy sizes the outer viewport 2 * 10^38 wide, whose nested
    // viewport fills it, so the filtered box passes `f32`.
    refused_for_memory(
        &svg_of(
            r##"<defs><svg id="outer"><g><svg viewBox="0 0 1 1"><rect width="1" height="1"/></svg></g></svg></defs><use href="#outer" width="2e38" height="2e38" filter="blur(1)"/>"##,
        ),
        SvgFonts::None,
    );
}

#[test]
fn a_tile_not_covering_a_box_known_only_from_above_is_refused() {
    let pattern =
        r#"<pattern id="p" width="0.25" height="0.25"><rect width="1" height="1"/></pattern>"#;
    let documents = [
        svg_of(&format!(
            r##"{pattern}<rect x="1000" width="0.001%" height="10" fill="url(#p)"/>"##
        )),
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10" viewBox="0 0 1 1">{pattern}<rect x="1000" width="0.005%" height="10" fill="url(#p)"/></svg>"##
        ),
        svg_of(&format!(
            r##"{pattern}<g font-size="0.0001"><rect x="1000" width="1em" height="10" fill="url(#p)"/></g>"##
        )),
        svg_of(&format!(
            r##"{pattern}<defs><rect id="r" x="1000" width="0.0001" height="1" fill="context-fill"/></defs><use href="#r" fill="url(#p)"/>"##
        )),
        svg_of(&format!(
            r##"{pattern}<defs><rect id="r" width="1.4e-45" height="1" fill="context-fill"/></defs><use href="#r" fill="url(#p)"/>"##
        )),
    ];
    for svg in documents {
        refused_for_memory(&svg, SvgFonts::None);
    }
    refused_for_memory(
        &svg_of(&format!(
            r##"{pattern}<text x="1000" y="8" font-size="1e-4" fill="url(#p)">a</text>"##
        )),
        SvgFonts::System,
    );
    let half = svg_of(&format!(
        r##"{pattern}<rect width="50%" height="50%" fill="url(#p)"/>"##
    ));
    assert_eq!(opened_and_rendered(&half), Ok(()));
}

#[test]
fn a_copied_text_s_tile_takes_the_box_the_copy_lays_out() {
    // The copy's font of 3 * 10^38 makes the text's box past `f32`.
    refused_for_memory(
        &svg_of(
            r##"<defs><pattern id="p" width="2" height="1"><rect width="1" height="1"/></pattern><text id="t" y="8" fill="url(#p)">a</text></defs><use href="#t" font-size="3e38"/>"##,
        ),
        SvgFonts::System,
    );
}

#[test]
fn a_marker_s_lengths_take_its_own_font_and_the_least_viewport() {
    let marker = |font: &str, attributes: &str| {
        format!(
            r##"<g font-size="{font}"><marker id="m" viewBox="0 0 1 1" {attributes}><rect width="1" height="1"/></marker></g>"##
        )
    };
    let documents = [
        // 1 em of a 10^30 font times a stroke 10^10 wide passes `f32`, and
        // of a 10^-30 font times 10^-20 rounds to nothing.
        svg_of(&format!(
            r##"{}<path d="M0 0 L10 10" stroke="black" stroke-width="1e10" marker-start="url(#m)"/>"##,
            marker("1e30", r#"markerWidth="1em" markerHeight="1""#)
        )),
        svg_of(&format!(
            r##"{}<path d="M0 0 L10 10" stroke="black" stroke-width="1e-20" marker-start="url(#m)"/>"##,
            marker("1e-30", r#"markerWidth="1em" markerHeight="1""#)
        )),
        // Percentages of a viewport 10^-20 wide round to nothing.
        svg_of(
            r##"<svg width="1e-20" height="1e-20"><defs><marker id="m" viewBox="0 0 1 1" markerWidth="1e-10%"><rect width="1" height="1"/></marker></defs><path d="M0 0 L1 1" stroke="black" stroke-width="1e-10%" marker-start="url(#m)"/></svg>"##,
        ),
    ];
    for svg in documents {
        refused_for_memory(&svg, SvgFonts::None);
    }
    let plain = svg_of(&format!(
        r##"{}<path d="M0 0 L10 10" stroke="black" marker-start="url(#m)"/>"##,
        marker("10", r#"markerWidth="1em""#)
    ));
    assert_eq!(opened_and_rendered(&plain), Ok(()));
}

#[test]
fn a_miter_limit_past_f32_is_refused() {
    for body in [
        r#"<rect width="10" height="10" stroke="black" stroke-miterlimit="1e39"/>"#,
        r#"<style>rect { stroke-miterlimit: 1e39 }</style><rect width="10" height="10" stroke="black"/>"#,
        r##"<defs><rect id="r" width="10" height="10" stroke="black"/></defs><use href="#r" stroke-miterlimit="1e39"/>"##,
    ] {
        refused_for_memory(&svg_of(body), SvgFonts::None);
    }
    let plain = svg_of(r#"<rect width="10" height="10" stroke="black" stroke-miterlimit="1e38"/>"#);
    assert_eq!(opened_and_rendered(&plain), Ok(()));
}

#[test]
fn an_fe_image_s_region_and_corner_round_as_resvg_moves_them() {
    // Unmoved, the region's right edge at 8,193.3 rounds a ULP of 2^-10
    // past 10 columns; moved, it holds 10, which clip the lit layer 11
    // wide. Around it, a group's layer moves 40 pixels and back before the
    // corner at -0.3 rounds, which then clips the lit layer to 9 of 10.
    let lit = |width: u32| {
        format!(
            r##"<filter id="l" filterUnits="userSpaceOnUse" x="0" y="0" width="{width}" height="10"><feDiffuseLighting><feDistantLight/></feDiffuseLighting></filter><g id="k"><rect width="{width}" height="10" filter="url(#l)"/></g>"##
        )
    };
    let wide = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="8200" height="10"><defs>{}</defs><filter id="f" filterUnits="userSpaceOnUse" primitiveUnits="userSpaceOnUse" x="0" y="0" width="10" height="10"><feImage href="#k"/></filter><g transform="translate(8183.30029296875 0)"><rect width="10" height="10" filter="url(#f)"/></g></svg>"##,
        lit(11)
    );
    let moved = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs>{}</defs><filter id="f" filterUnits="userSpaceOnUse" primitiveUnits="userSpaceOnUse" x="0" y="0" width="10" height="10"><feImage href="#k" x="-0.3" y="0" width="10" height="10"/></filter><g opacity="0.5"><rect x="-40" width="1" height="1"/><g transform="translate(0.3 0)"><rect width="10" height="10" filter="url(#f)"/></g></g></svg>"##,
        lit(10)
    );
    for svg in [wide, moved] {
        refused_for_memory(&svg, SvgFonts::None);
    }
}

#[test]
fn markers_on_basic_shapes_are_priced_and_bounded() {
    let huge_marker = r##"<defs><marker id="m" overflow="visible" viewBox="0 0 1 1" markerWidth="1e30" markerHeight="1"><rect width="1" height="1"/></marker></defs>"##;
    for shape in [
        r##"<rect width="10" height="10" stroke="black" stroke-width="1e10" marker-start="url(#m)"/>"##,
        r##"<circle cx="5" cy="5" r="5" stroke="black" stroke-width="1e10" marker-start="url(#m)"/>"##,
        r##"<ellipse cx="5" cy="5" rx="5" ry="4" stroke="black" stroke-width="1e10" marker-start="url(#m)"/>"##,
    ] {
        refused_for_memory(&svg_of(&format!("{huge_marker}{shape}")), SvgFonts::None);
    }
    // Working-set pricing through `self.marked` covers basic shapes too:
    // a 6-level 4x use fan-out inside a marker exceeds the parse budget on
    // rect, circle, and ellipse just as it does on path.
    let fanout = r##"<defs><g id="u0"><rect width="1" height="1"/></g><g id="u1"><use href="#u0"/><use href="#u0"/><use href="#u0"/><use href="#u0"/></g><g id="u2"><use href="#u1"/><use href="#u1"/><use href="#u1"/><use href="#u1"/></g><g id="u3"><use href="#u2"/><use href="#u2"/><use href="#u2"/><use href="#u2"/></g><g id="u4"><use href="#u3"/><use href="#u3"/><use href="#u3"/><use href="#u3"/></g><g id="u5"><use href="#u4"/><use href="#u4"/><use href="#u4"/><use href="#u4"/></g><g id="u6"><use href="#u5"/><use href="#u5"/><use href="#u5"/><use href="#u5"/></g><marker id="heavy" viewBox="0 0 1 1" markerWidth="2" markerHeight="2"><use href="#u6"/><use href="#u6"/><use href="#u6"/><use href="#u6"/></marker></defs>"##;
    for shape in [
        r##"<rect width="10" height="10" stroke="black" marker-mid="url(#heavy)"/>"##,
        r##"<circle cx="5" cy="5" r="5" stroke="black" marker-mid="url(#heavy)"/>"##,
        r##"<ellipse cx="5" cy="5" rx="5" ry="4" stroke="black" marker-mid="url(#heavy)"/>"##,
    ] {
        refused_for_memory(&svg_of(&format!("{fanout}{shape}")), SvgFonts::None);
    }
    let filtered = r##"<defs><marker id="m"><rect width="1" height="1"/></marker></defs><rect x="-3e38" width="3e38" height="10" stroke="black" marker-start="url(#m)" filter="blur(1)"/>"##;
    refused_for_memory(&svg_of(filtered), SvgFonts::None);
    let plain = svg_of(
        r##"<defs><marker id="ok" viewBox="0 0 1 1" markerWidth="2" markerHeight="2"><rect width="1" height="1"/></marker></defs><rect width="10" height="10" stroke="black" marker-start="url(#ok)"/>"##,
    );
    assert_eq!(opened_and_rendered(&plain), Ok(()));
}

#[test]
fn ordinary_patterns_and_fe_image_with_default_obb_filters_render() {
    // 1.2_f32 * 20.0 = 24.000002_f32 sits within f32 ULP drift of 24.0, so an
    // over-broad drift guard rejected both of these valid 1x SVGs even though
    // pattern tiles render from (0, 0) and a top-level single-band feImage can
    // use a lone band.
    let pattern = r##"<svg xmlns="http://www.w3.org/2000/svg" width="30" height="30"><pattern id="p" width="30" height="30" patternUnits="userSpaceOnUse"><filter id="l"><feDiffuseLighting><feDistantLight/></feDiffuseLighting></filter><rect x="5" y="5" width="20" height="20" filter="url(#l)"/></pattern><rect width="30" height="30" fill="url(#p)"/></svg>"##;
    let fe_image = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><defs><filter id="l"><feDiffuseLighting><feDistantLight/></feDiffuseLighting></filter><g id="k"><rect x="2" y="2" width="15" height="15" filter="url(#l)"/></g><filter id="f"><feImage href="#k"/></filter></defs><rect x="5" y="5" width="20" height="20" filter="url(#f)"/></svg>"##;
    for (name, svg) in [("pattern", pattern), ("fe_image", fe_image)] {
        assert_eq!(opened_and_rendered(svg), Ok(()), "{name}");
    }
}

#[test]
fn an_embedded_gif_whose_logical_screen_exceeds_max_edge_is_dropped() {
    // 40-byte GIF89a with a 65535x1 logical screen descriptor and a 1x1 frame.
    let gif = "data:image/gif;base64,R0lGODlh//8BAIAAAP8AAAAAACwAAAAAAQABAAACAkQBADs=";
    let image = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><image width="1e34" height="1e34" preserveAspectRatio="xMidYMid slice" href="{gif}"/></svg>"##
    );
    let fe_image_plain = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><filter id="f" filterUnits="userSpaceOnUse" primitiveUnits="userSpaceOnUse" x="0" y="0" width="10" height="10"><feImage href="{gif}" width="10" height="10"/></filter><rect width="10" height="10" filter="url(#f)"/></svg>"##
    );
    let fe_image_slice = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><filter id="f" filterUnits="userSpaceOnUse" primitiveUnits="userSpaceOnUse" x="0" y="0" width="10" height="10"><feImage href="{gif}" width="1e34" height="1e34" preserveAspectRatio="xMidYMid slice"/></filter><rect width="10" height="10" filter="url(#f)"/></svg>"##
    );
    assert_eq!(opened_and_rendered(&image), Ok(()));
    assert_eq!(opened_and_rendered(&fe_image_plain), Ok(()));
    refused_for_memory(&fe_image_slice, SvgFonts::None);
}
