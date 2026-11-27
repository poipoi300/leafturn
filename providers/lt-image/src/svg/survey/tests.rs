use std::f32::consts::SQRT_2;

use resvg::tiny_skia::{Path, PathBuilder};
use resvg::usvg::roxmltree::ParsingOptions;

use super::super::fonts::tests::{Shape as Outline, database, font};
use super::*;

fn document(body: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="10" height="10">{body}</svg>"#
    )
}

fn parsed(text: &str) -> Document<'_> {
    let options = ParsingOptions {
        allow_dtd: true,
        ..ParsingOptions::default()
    };
    Document::parse_with_options(text, options).unwrap()
}

/// What any document of this text holds before conversion: usvg's own
/// bytes, its ids and its style sheet.
fn fixed(document: &Document) -> u64 {
    let ids: u64 = document
        .descendants()
        .flat_map(|node| node.attributes())
        .filter(|attribute| attribute.name() == "id" && tree::copied(attribute.namespace()))
        .map(|id| ID_BYTES + id.value().len() as u64)
        .sum();
    let mut sheet = css::Sheet::default();
    for style in document
        .descendants()
        .filter(|node| node.has_tag_name("style"))
    {
        css::count(style.text().unwrap_or_default(), &mut sheet).unwrap();
    }
    DOCUMENT_BYTES + ids + sheet.bytes()
}

fn none() -> Arc<Database> {
    Arc::new(Database::new())
}

/// The price of converting `text` with `fonts`, without a budget and past
/// what any document of it holds.
fn converting_with(text: &str, fonts: &Arc<Database>) -> Result<u64, ProviderError> {
    let document = parsed(text);
    price(&document, fonts, u64::MAX).map(|price| price - fixed(&document))
}

fn converting(text: &str) -> Result<u64, ProviderError> {
    converting_with(text, &none())
}

/// The price of converting a document holding `body`.
fn price_of(body: &str) -> Result<u64, ProviderError> {
    converting(&document(body))
}

/// `count` elements at the flat rate.
fn elements(count: u64) -> u64 {
    count * ELEMENT_BYTES
}

/// What usvg copies for a declaration of `value` onto one element.
fn copy(value: &str) -> u64 {
    value.len() as u64 + DECLARATION_BYTES
}

const PEN: Pen = Pen {
    width: 1.0,
    round: false,
};

const HERE: Place = Place::Exact { res_scale: 1.0 };

fn built(build: impl FnOnce(&mut PathBuilder)) -> Path {
    let mut builder = PathBuilder::new();
    build(&mut builder);
    builder.finish().unwrap()
}

/// The curve `M0 0 C1 1 2 1 3 0`.
fn curve() -> Path {
    built(|builder| {
        builder.move_to(0.0, 0.0);
        builder.cubic_to(1.0, 1.0, 2.0, 1.0, 3.0, 0.0);
    })
}

/// What usvg holds stroking `data` with `pen` at `place`.
fn stroking(data: &Path, pen: Pen, place: Place) -> u64 {
    STROKE_BYTES + VERB_BYTES * stroke::outline(data, pen, place, u64::MAX).unwrap()
}

#[test]
fn elements_cost_a_flat_rate_and_resources_cost_nothing_in_place() {
    assert_eq!(price_of("<rect/><rect/>"), Ok(elements(3)));
    // A resource stays in usvg's document tree, converted only where named.
    assert_eq!(
        price_of(r#"<defs><pattern id="p"><rect fill="url(#p)"/><rect/></pattern></defs>"#),
        Ok(elements(5))
    );
    // Nothing named, or a name of the wrong kind, copies nothing.
    assert_eq!(
        price_of(
            r##"<rect id="r"/><rect fill="url(#missing)" clip-path="url(#r)" mask="url(#r)"/>"##
        ),
        Ok(elements(3))
    );
    // Every document holds usvg's own bytes and every id twice over.
    let root = parsed(r#"<svg xmlns="http://www.w3.org/2000/svg" id="root"/>"#);
    assert_eq!(
        price(&root, &none(), u64::MAX),
        Ok(DOCUMENT_BYTES + ID_BYTES + 4 + elements(1))
    );
}

#[test]
fn a_use_copies_its_target_once_per_use() {
    assert_eq!(
        price_of(r##"<g id="a"><rect/><rect/></g><use xlink:href="#a"/>"##),
        Ok(elements(8))
    );
    // svg 1, a 2, b 1 + 2 × (use 1 + a 2), two uses of b 2 × (1 + 7).
    let nested = r##"<g id="a"><rect/></g><g id="b"><use href="#a"/><use href="#a"/></g>
        <use href="#b"/><use href="#b"/>"##;
    assert_eq!(price_of(nested), Ok(elements(26)));
    assert_eq!(price_of(r##"<use href="#missing"/>"##), Ok(elements(2)));
}

#[test]
fn every_parse_copies_its_attributes_declarations_geometry_and_data() {
    // Two attributes past the four an element's rate covers.
    assert_eq!(
        price_of(r#"<rect a="1" b="2" c="3" d="4" e="5" f="6"/>"#),
        Ok(elements(2) + 2 * ATTRIBUTE_BYTES)
    );
    // The path, then a copy for each `use`: its points and declarations.
    let path =
        r##"<path id="p" d="M0 0 L1 1 L2 2" style="fill:red"/><use href="#p"/><use href="#p"/>"##;
    assert_eq!(
        price_of(path),
        Ok(elements(1 + 1 + 2 * 2) + 3 * (3 * POINT_BYTES + copy("red")))
    );
    // A `data:` image is decoded for every copy too.
    let url = "data:image/png;base64,AAAA";
    let image = format!(r##"<image id="i" href="{url}"/><use href="#i"/>"##);
    assert_eq!(
        price_of(&image),
        Ok(elements(1 + 1 + 2) + 2 * DATA_BYTES * url.len() as u64)
    );
    let upper = parsed(r#"<image xmlns="http://www.w3.org/2000/svg" href=" DATA:x"/>"#);
    assert_eq!(data_url(upper.root_element()), Some(" DATA:x"));
    // usvg writes `marker` and `font` as several declarations.
    assert_eq!(
        price_of(r#"<g style="marker:none"/>"#),
        Ok(elements(2) + 3 * copy("none"))
    );
    assert_eq!(
        price_of(r#"<g style="font:12px serif"/>"#),
        Ok(elements(2) + FONT_DECLARATIONS * copy("12px serif"))
    );
}

/// A pattern of three rects, kept in place: svg, defs, pattern and rects.
const PATTERN: &str = r#"<defs><pattern id="p"><rect/><rect/><rect/></pattern></defs>"#;

#[test]
fn paints_are_copied_per_shape_and_per_glyph_as_usvg_cascades_them() {
    let base = elements(6);
    let painted = |body: &str| price_of(&format!("{PATTERN}{body}")).map(|price| price - base);
    assert_eq!(painted(r#"<rect fill="url(#p)"/>"#), Ok(elements(1 + 3)));
    // Inherited by each shape, through `use` too.
    assert_eq!(
        painted(r#"<g stroke="url('#p')"><rect/><rect/></g>"#),
        Ok(elements(1 + 2 * 4))
    );
    assert_eq!(
        painted(r##"<rect id="r"/><use href="#r" fill="url(#p)"/>"##),
        Ok(elements(1 + 1 + 4))
    );
    // `style` beats the attribute, `!important` beats `style`, `none` and
    // `inherit` work as usvg reads them.
    assert_eq!(
        painted(r#"<rect fill="url(#p)" style="fill:red"/>"#),
        Ok(elements(1) + copy("red"))
    );
    // The rule is copied onto every rect it matches each time usvg parses
    // one: the pattern's three in place and three converted, and the shape.
    assert_eq!(
        painted(r#"<style>rect{fill:url(#p) !important}</style><rect style="fill:red"/>"#)
            .map(|price| price - elements(1)),
        Ok(elements(1 + 3) + 7 * copy("url(#p)") + copy("red"))
    );
    assert_eq!(
        painted(r#"<g fill="url(#p)"><rect fill="none"/><rect fill="inherit"/></g>"#),
        Ok(elements(1 + 1 + 4))
    );
    // A text may copy the paint for every glyph, besides its layout.
    assert_eq!(
        painted(r#"<text fill="url(#p)">abcd</text>"#),
        Ok(elements(1 + 4 * 3) + TEXT_BYTES + 4 * CLUSTER_BYTES)
    );
    // A gradient copies its stops, or its template's.
    let gradients = r##"<defs><linearGradient id="g"><stop/><stop/></linearGradient>
        <radialGradient id="h" xlink:href="#g"/></defs><rect fill="url(#g)"/><rect fill="url(#h)"/>"##;
    assert_eq!(price_of(gradients), Ok(elements(8) + 2 * 2 * STOP_BYTES));
    let template = r##"<defs><pattern id="t"><rect/><rect/></pattern><pattern id="u" href="#t"/></defs>
        <rect fill="url(#u)"/>"##;
    assert_eq!(price_of(template), Ok(elements(7 + 2)));
}

#[test]
fn markers_are_copied_at_every_vertex_they_may_take() {
    let marker = r#"<defs><marker id="m"><rect/><rect/></marker></defs>"#;
    let base = elements(5);
    let marked = |body: &str| price_of(&format!("{marker}{body}")).map(|price| price - base);
    // Two segments, a subpath and the two ends: five mid-markers of two rects.
    assert_eq!(
        marked(r#"<path marker-mid="url(#m)" d="M0 0 L10 10 L20 0"/>"#),
        Ok(elements(1 + 5 * 2) + 3 * POINT_BYTES)
    );
    assert_eq!(
        marked(r#"<line style="marker: url(#m)"/>"#),
        Ok(elements(1 + (1 + 4 + 1) * 2) + 3 * copy("url(#m)"))
    );
    assert_eq!(
        marked(r#"<polygon marker-start="url(#m)" marker-end="url(#m)" points="0,0 1,1 2,0"/>"#),
        Ok(elements(1 + 2 * 2) + 3 * POINT_BYTES)
    );
    // A marker inherited by its own content is skipped there, as usvg does.
    let inherited = r#"<svg xmlns="http://www.w3.org/2000/svg" marker-end="url(#m)">
        <defs><marker id="m"><path d="M0 0"/></marker></defs><line/></svg>"#;
    // svg, defs, marker and path; the line and the one path it copies.
    assert_eq!(converting(inherited), Ok(elements(4 + 1 + 1) + POINT_BYTES));
    // A marker painting with the shape's paint copies that paint too.
    let context = format!(
        r#"{PATTERN}<defs><marker id="c"><rect fill="context-stroke"/></marker></defs>
        <line stroke="url(#p)" marker-end="url(#c)"/>"#
    );
    // svg, two defs, pattern 4, marker 2; the line 1, its stroke 3 and one
    // marker of one rect copying the stroke; and the line's outline.
    let line = built(|builder| {
        builder.move_to(0.0, 0.0);
        builder.line_to(0.0, 0.0);
    });
    assert_eq!(
        price_of(&context),
        Ok(elements(9 + 1 + 3 + 1 + 3) + stroking(&line, PEN, HERE))
    );
    // A long path of markers outgrows a small budget.
    let points = "1 1 ".repeat(2000);
    let bomb = document(&format!(
        r#"{marker}<polyline marker-mid="url(#m)" points="{points}"/>"#
    ));
    assert_eq!(
        price(&parsed(&bomb), &none(), 1 << 20),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
}

#[test]
fn stroked_shapes_hold_the_outline_usvg_measures_them_with() {
    let curved = r#"<path d="M0 0 C1 1 2 1 3 0" stroke="red"/>"#;
    assert_eq!(
        price_of(curved),
        Ok(elements(2) + 4 * POINT_BYTES + stroking(&curve(), PEN, HERE))
    );
    // Only the largest outline is alive at once.
    let zigzag = built(|builder| {
        builder.move_to(0.0, 0.0);
        builder.line_to(1.0, 1.0);
        builder.line_to(2.0, 0.0);
        builder.line_to(3.0, 1.0);
    });
    let two = format!(r#"{curved}<path d="M0 0 L1 1 L2 0 L3 1" stroke="red"/>"#);
    let largest = stroking(&curve(), PEN, HERE).max(stroking(&zigzag, PEN, HERE));
    assert_eq!(price_of(&two), Ok(elements(3) + 8 * POINT_BYTES + largest));
    // With the inherited width, joins and caps.
    let round = Pen {
        width: 3.0,
        round: true,
    };
    for style in [
        r#"stroke-linejoin="round""#,
        r#"style="stroke-linecap: round""#,
    ] {
        let inherited = format!(
            r#"<g stroke="red" stroke-width="3" {style}><path d="M0 0 C1 1 2 1 3 0"/></g>"#
        );
        let copies = if style.starts_with("style") {
            copy("round")
        } else {
            0
        };
        assert_eq!(
            price_of(&inherited),
            Ok(elements(3) + copies + 4 * POINT_BYTES + stroking(&curve(), round, HERE))
        );
    }
    // Not stroked: `none`, no width, or inside a clip path.
    assert_eq!(
        price_of(r#"<g stroke="red"><path d="M0 0 C1 1 2 1 3 0" stroke="none"/></g>"#),
        Ok(elements(3) + 4 * POINT_BYTES)
    );
    assert_eq!(
        price_of(r#"<path d="M0 0 C1 1 2 1 3 0" stroke="red" stroke-width="0"/>"#),
        Ok(elements(2) + 4 * POINT_BYTES)
    );
    let clipped = r#"<clipPath id="c"><path d="M0 0 C1 1 2 1 3 0" stroke="red"/></clipPath><g clip-path="url(#c)"/>"#;
    assert_eq!(price_of(clipped), Ok(elements(5) + 4 * POINT_BYTES));
    // A width in other units is bounded, never counted exactly.
    let em = price_of(r#"<path d="M0 0 C1 1 2 1 3 0" stroke="red" stroke-width="1em"/>"#);
    let bounded = stroking(
        &curve(),
        Pen {
            width: 12.0,
            round: false,
        },
        Place::Bounded {
            scale: 1.0,
            shift: 0.0,
        },
    );
    assert_eq!(em, Ok(elements(2) + 4 * POINT_BYTES + bounded));
}

#[test]
fn curves_the_stroker_cannot_be_trusted_with_and_runaway_arcs_are_refused() {
    let refused = |body: &str| price_of(body) == Err(ProviderError::LimitExceeded(Limit::Memory));
    // Too wide a cubic curve, or an outline too far out.
    assert!(refused(
        r#"<path d="M0 0 C40000 0 40000 40000 0 40000" stroke="red"/>"#
    ));
    assert!(refused(
        r#"<path d="M0 0 C1 1 2 1 3 0" stroke="red" style="stroke-width:4e6"/>"#
    ));
    assert!(refused(r#"<path d="M2e6 0 Q2e6 1 2e6 2" stroke="red"/>"#));
    // An arc of too many curves, stroked or not.
    assert!(refused(r#"<circle r="1e30"/>"#));
    assert!(refused(r#"<path d="M0 0 A1e30 1e30 0 1 1 1e30 0"/>"#));
    // Lines, unstroked curves and large circles are counted.
    assert!(price_of(r#"<path d="M0 0 L1e30 1e30" stroke="red"/><rect width="40000" height="1" stroke="red"/>"#).is_ok());
    assert!(price_of(r#"<path d="M0 0 C40000 0 40000 40000 0 40000"/>"#).is_ok());
    assert!(price_of(r#"<circle r="20000" stroke="red"/>"#).is_ok());
    // A circle whose radius is known only as a bound costs at least as much.
    let exact = price_of(r#"<g font-size="2000"><circle r="20000" stroke="red"/></g>"#).unwrap();
    let bounded = price_of(r#"<g font-size="2000"><circle r="10em" stroke="red"/></g>"#).unwrap();
    assert!(bounded >= exact, "{bounded} < {exact}");
    // A small budget refuses a large outline as soon as it is counted.
    let budget = DOCUMENT_BYTES + elements(2) + 4 * POINT_BYTES;
    let text = document(r#"<path d="M0 0 C1 1 2 1 3 0" stroke="red"/>"#);
    assert_eq!(
        price(&parsed(&text), &none(), budget),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
}

#[test]
fn rotated_or_skewed_shapes_and_turning_markers_are_stroked_where_they_land() {
    let rotated = price_of(r#"<path d="M0 0 C1 1 2 1 3 0" stroke="red" transform="rotate(45)"/>"#);
    let absolute = stroking(
        &curve(),
        PEN,
        Place::Bounded {
            scale: SQRT_2,
            shift: 0.0,
        },
    );
    let local = stroking(&curve(), PEN, HERE);
    assert!(absolute > local);
    assert_eq!(rotated, Ok(elements(2) + 4 * POINT_BYTES + absolute));
    // Moving and scaling do not skew.
    let scaled = price_of(
        r#"<path d="M0 0 C1 1 2 1 3 0" stroke="red" transform="translate(5 5) scale(2)"/>"#,
    );
    assert_eq!(scaled, Ok(elements(2) + 4 * POINT_BYTES + local));
    let skewed =
        price_of(r#"<g transform="skewX(10)"><path d="M0 0 C1 1 2 1 3 0" stroke="red"/></g>"#);
    assert!(skewed.unwrap() > elements(3) + 4 * POINT_BYTES + local);
    // A marker turned to follow its path strokes its content turned: here
    // ten units out at its own scale, within 16.
    let marker = |orient: &str| {
        price_of(&format!(
            r#"<marker id="m" orient="{orient}"><path d="M0 0 C1 1 2 1 3 0" stroke="red"/></marker>
            <path d="M0 0 L10 0" marker-end="url(#m)"/>"#
        ))
    };
    let turned = stroking(
        &curve(),
        PEN,
        Place::Bounded {
            scale: 1.0,
            shift: 16.0,
        },
    );
    let fixed = marker("0").unwrap();
    assert_eq!(marker("auto"), Ok(fixed - local + turned));
}

#[test]
fn text_holds_its_clusters_outlines_cached_glyphs_and_shaping() {
    let fonts = database(
        vec![font(
            "Alpha",
            &[('a', Outline::Polygon(6)), ('b', Outline::Round(8))],
            &[],
        )],
        "Alpha",
    );
    let text = |body: &str| converting_with(&document(body), &fonts);
    // `a` has seven segments, `b` five.
    let (a, b) = (7 * OUTLINE_SEGMENT_BYTES, 5 * OUTLINE_SEGMENT_BYTES);
    let cache = 2 * GLYPH_BYTES + a + b;
    let drawn = TEXT_BYTES + cache + SHAPING_BYTES;
    assert_eq!(
        text("<text>abab</text>"),
        Ok(elements(2) + 4 * CLUSTER_BYTES + 2 * (a + b) + drawn)
    );
    // Each span draws its own characters; glyphs are cached once.
    assert_eq!(
        text("<text>ab<tspan>ba</tspan></text>"),
        Ok(elements(3) + 4 * CLUSTER_BYTES + 2 * (a + b) + drawn)
    );
    assert_eq!(
        text("<text><a>ab</a></text>"),
        Ok(elements(3) + 2 * CLUSTER_BYTES + a + b + drawn)
    );
    // What no face has is drawn as the family's `.notdef`, a square.
    let notdef = 5 * OUTLINE_SEGMENT_BYTES;
    assert_eq!(
        text("<text>z</text>"),
        Ok(elements(2)
            + TEXT_BYTES
            + CLUSTER_BYTES
            + notdef
            + GLYPH_BYTES
            + notdef
            + SHAPING_BYTES)
    );
    // Without fonts nothing is drawn or shaped; outside `text`, nothing at all.
    assert_eq!(
        price_of("<text>abab</text>"),
        Ok(elements(2) + TEXT_BYTES + 4 * CLUSTER_BYTES)
    );
    assert_eq!(text("<tspan>ab</tspan><a>ab</a>"), Ok(elements(3)));
    // A text path holds another copy of the path it follows.
    let along = text(
        r##"<path id="p" d="M0 0 L5 0 L9 9"/><text><textPath href="#p">ab</textPath></text>"##,
    );
    assert_eq!(
        along,
        Ok(elements(4) + 2 * 3 * POINT_BYTES + 2 * CLUSTER_BYTES + a + b + drawn)
    );
    let runaway = text(
        r##"<defs><clipPath><path id="p" d="M0 0 A1e30 1e30 0 1 1 1e30 0"/></clipPath></defs>
        <text><textPath href="#p">ab</textPath></text>"##,
    );
    assert_eq!(runaway, Err(ProviderError::LimitExceeded(Limit::Memory)));
}

#[test]
fn stroked_text_holds_its_glyphs_outlines_where_layout_may_put_them() {
    let fonts = database(
        vec![font(
            "Alpha",
            &[('a', Outline::Polygon(6)), ('b', Outline::Round(8))],
            &[],
        )],
        "Alpha",
    );
    let mut glyphs = Glyphs::new(Arc::clone(&fonts));
    let family = glyphs.family(None);
    let drawn = glyphs.glyphs(&family, (0, &['a', 'b']), &['a', 'b']);
    let stroking = |place: Place| {
        let verbs: u64 = drawn
            .iter()
            .flatten()
            .map(|&glyph| {
                stroke::outline(&glyphs.outline(glyph, 12.0).unwrap(), PEN, place, u64::MAX)
                    .unwrap()
            })
            .sum();
        STROKE_BYTES + VERB_BYTES * verbs
    };
    let plain = converting_with(&document("<text>ab</text>"), &fonts).unwrap();
    let text = |attributes: &str| {
        converting_with(&document(&format!("<text {attributes}>ab</text>")), &fonts)
            .map(|price| price - plain)
    };
    // At 10, 20: two glyphs, twice their advances and a font size, within 256.
    assert_eq!(
        text(r#"x="10" y="20" stroke="red""#),
        Ok(stroking(Place::Moved { magnitude: 256.0 }))
    );
    // Turned glyphs are bounded instead.
    assert_eq!(
        text(r#"stroke="red" rotate="30""#),
        Ok(stroking(Place::Bounded {
            scale: 1.0,
            shift: 128.0
        }))
    );
    // Glyphs stretched by a factor not known before layout are refused.
    let stretched = r#"textLength="100" lengthAdjust="spacingAndGlyphs""#;
    assert_eq!(
        text(&format!("{stretched} stroke=\"red\"")),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
    assert!(text(stretched).is_ok());
    // A clip path strokes nothing.
    let clip = |stroke: &str| {
        converting_with(
            &document(&format!(
                r#"<clipPath id="c"><text {stroke}>ab</text></clipPath><g clip-path="url(#c)"/>"#
            )),
            &fonts,
        )
    };
    assert_eq!(clip(r#"stroke="red""#), clip(""));
}

/// A survey of `document` without fonts or a style sheet.
fn surveying<'a, 'input>(document: &'a Document<'input>) -> Survey<'a, 'input> {
    surveying_with(document, &none())
}

/// A survey of `document` with `fonts` and its style sheet.
fn surveying_with<'a, 'input>(
    document: &'a Document<'input>,
    fonts: &Arc<Database>,
) -> Survey<'a, 'input> {
    let mut sheet = StyleSheet::new();
    for style in document
        .descendants()
        .filter(|node| node.has_tag_name("style"))
    {
        sheet.parse_more(style.text().unwrap_or_default());
    }
    Survey::new(
        Tree::of(document),
        sheet,
        viewport(document),
        Glyphs::new(Arc::clone(fonts)),
        u64::MAX,
    )
}

/// How far the first element of `body`, a `text`, may lay its glyphs out,
/// and whether it may turn or stretch them.
fn layout(body: &str) -> (f32, bool, bool) {
    let text = document(body);
    let document = parsed(&text);
    let mut survey = surveying(&document);
    let node = document.root_element().first_element_child().unwrap();
    let declared = survey.cascade(node).unwrap().declared;
    let mut inherited = inherit(Inherited::default(), &declared, survey.percent);
    survey
        .layout(node, Inherited::default(), &mut inherited)
        .unwrap();
    assert!(inherited.text);
    (
        f32::from_bits(inherited.reach),
        inherited.rotated,
        inherited.stretched,
    )
}

#[test]
fn text_layout_is_bounded_by_positions_shifts_and_advances() {
    // Positions 30 and 20, shifts 3, 5 and 3, three glyphs each advancing
    // twice 2 em and a spacing, and a font size for the baseline.
    let spaced = r#"<text x="10 30" y="20" dx="1 2" font-size="10" letter-spacing="1">ab<tspan dy="5" baseline-shift="3">c</tspan></text>"#;
    assert_eq!(
        layout(spaced),
        (
            30.0 + 20.0 + 3.0 + 5.0 + 3.0 + 2.0 * 3.0 * 21.0 + 20.0,
            false,
            false
        )
    );
    let words =
        r#"<text word-spacing="normal" letter-spacing="2em" baseline-shift="super">a</text>"#;
    assert_eq!(layout(words), (12.0 + 2.0 * 48.0 + 24.0, false, false));
    assert!(layout(r#"<text rotate="5">a</text>"#).1);
    assert!(layout(r#"<text writing-mode="tb">a</text>"#).1);
    // A stretched length moves glyphs as far, both ways.
    assert_eq!(
        layout(r#"<text textLength="50" lengthAdjust="spacingAndGlyphs">a</text>"#),
        (100.0 + 48.0 + 24.0, false, true)
    );
    assert!(!layout(r#"<text textLength="50" lengthAdjust="spacing">a</text>"#).2);
    // Along a path, as far as the path reaches, its transform applied.
    let along = r##"<text>a<textPath href="#p">b</textPath><textPath href="#missing"/></text>
        <path id="p" d="M100 0 L200 0" transform="translate(50)"/>"##;
    assert_eq!(layout(along), (250.0 + 2.0 * 48.0 + 24.0, true, false));
}

#[test]
fn laying_text_out_counts_the_cascade_it_needs() {
    // Every span tests every rule. Laying the text out cascades them all
    // before the walk reaches any, so it must stop once the tests pass the
    // limit.
    let rules = "tspan{fill:red}".repeat(64);
    let spans = "<tspan>a</tspan>".repeat(64);
    let text = document(&format!("<style>{rules}</style><text>{spans}</text>"));
    let document = parsed(&text);
    let mut survey = surveying(&document);
    survey.max_matches = 1024;
    let node = document
        .descendants()
        .find(|node| node.has_tag_name("text"))
        .unwrap();
    let mut inherited = Inherited::default();
    assert_eq!(
        survey.layout(node, Inherited::default(), &mut inherited),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
    assert!(survey.matches <= 1024);
}

/// The bound on the absolute transform of the element with id `t`, placed
/// through every ancestor from the root by their attributes.
fn bound_of(text: &str) -> Bound {
    let document = parsed(text);
    let target = document
        .descendants()
        .find(|node| node.attribute("id") == Some("t"))
        .unwrap();
    let mut chain: Vec<Node> = target.ancestors().filter(Node::is_element).collect();
    chain.reverse();
    let inherited = chain
        .into_iter()
        .fold(Inherited::default(), |inherited, node| {
            placed(inherited, node, &attributes(node), 16_384.0)
        });
    Bound::of(&inherited)
}

fn attributes<'a>(node: Node<'a, '_>) -> Declared<'a> {
    let mut declared = [None; 18];
    for attribute in node.attributes() {
        declare(&mut declared, attribute.name(), attribute.value(), false);
    }
    declared
}

fn bound(skewed: bool, scale: f32, shift: f32) -> Bound {
    Bound {
        skewed,
        scale,
        shift,
    }
}

#[test]
fn absolute_transforms_are_bounded_through_viewports_transforms_and_uses() {
    let root = |attributes: &str, body: &str| {
        bound_of(&format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" {attributes}>{body}</svg>"#
        ))
    };
    // The root fills its size from its view box, wherever it says it is.
    assert_eq!(
        root(
            r#"id="t" x="9" viewBox="0 0 10 10" width="100" height="50""#,
            ""
        ),
        bound(false, 10.0, 150.0)
    );
    assert_eq!(
        root(r#"id="t" viewBox="-5 5 10 10""#, ""),
        bound(false, 1.0, 30.0)
    );
    assert_eq!(
        root(r#"id="t" viewBox="0 0 10 10" width="50%""#, ""),
        bound(false, 1.0, 15.0)
    );
    assert_eq!(root(r#"id="t" width="100""#, ""), bound(false, 1.0, 0.0));
    // Transforms scale by at most their norm and move by their offset.
    assert_eq!(
        root("", r#"<g id="t" transform="rotate(45)"/>"#),
        bound(true, SQRT_2, 0.0)
    );
    assert_eq!(
        root(
            "",
            r#"<g transform="translate(3 4)"><g id="t" transform="scale(2)"/></g>"#
        ),
        bound(false, 2.0, 4.0)
    );
    let translated = r#"<g transform="translate(1)"><g transform="translate(1)"><g id="t" transform="translate(1)"/></g></g>"#;
    assert_eq!(root("", translated), bound(false, 1.0, 3.0));
    assert!(root("", r#"<g id="t" transform="matrix(1 0 0.5 1 0 0)"/>"#).skewed);
    assert_eq!(
        root(
            "",
            r#"<g id="t" transform="scale(2)" transform-origin="10 20"/>"#
        ),
        bound(false, 2.0, 90.0)
    );
    assert_eq!(
        root("", r#"<g id="t" transform="nonsense"/>"#),
        bound(false, 1.0, 0.0)
    );
    // A nested viewport without a size may be as large as any.
    let nested = root("", r#"<svg id="t" x="1" viewBox="0 0 16384 16384"/>"#);
    assert_eq!(nested, bound(false, 1.0, 1.0 + 2.0 * 16_384.0));
    // A `use` moves what it names, and sizes a symbol's viewport.
    let text = r##"<svg xmlns="http://www.w3.org/2000/svg"><symbol id="s" viewBox="0 0 12 12"/>
        <use id="u" x="5" width="24" height="24" href="#s"/><g id="g"/></svg>"##;
    let document = parsed(text);
    let find = |id: &str| {
        document
            .descendants()
            .find(|node| node.attribute("id") == Some(id))
            .unwrap()
    };
    let used = placed(
        Inherited::default(),
        find("u"),
        &attributes(find("u")),
        16_384.0,
    );
    assert_eq!(used.size, [24f32.to_bits(); 2]);
    let symbol = placed(used, find("s"), &attributes(find("s")), 16_384.0);
    assert_eq!(Bound::of(&symbol), bound(false, 2.0, 5.0 + 48.0));
    assert_eq!(symbol.size, [0; 2]);
    // Anything else it names takes no size from it.
    let group = placed(used, find("g"), &attributes(find("g")), 16_384.0);
    assert_eq!(Bound::of(&group), bound(false, 1.0, 5.0));
    let free = placed(
        Inherited::default(),
        find("s"),
        &attributes(find("s")),
        16_384.0,
    );
    assert_eq!(Bound::of(&free).scale, 16_384.0 / 12.0);
}

#[test]
fn clip_paths_masks_filters_and_images_cost_their_content_per_use() {
    let clip = r##"<defs><clipPath id="c" clip-path="url(#d)"><rect/></clipPath><clipPath id="d"><rect/><rect/></clipPath>
        <mask id="m"><rect/></mask><filter id="f"><feFlood/><feImage href="#r"/></filter></defs>
        <rect id="r"/>"##;
    let base = price_of(clip).unwrap();
    assert_eq!(base, elements(13));
    let with = |body: &str| price_of(&format!("{clip}{body}")).map(|price| price - base);
    // The clip path's rect and its own clip path's two.
    assert_eq!(
        with(r#"<rect clip-path="url(#c)"/>"#),
        Ok(elements(1 + 1 + 2))
    );
    assert_eq!(with(r#"<g mask="url(#m)"/>"#), Ok(elements(1 + 1)));
    // Two primitives and the rect the image renders.
    assert_eq!(
        with(r#"<g filter="url(#f) blur(2px)"/>"#),
        Ok(elements(1 + 2 + 1))
    );
}

#[test]
fn reference_cycles_are_refused_unless_usvg_breaks_them() {
    let cycle = |body: &str| price_of(body) == Err(super::cycle());
    // usvg recurses until the stack overflows on these.
    assert!(cycle(
        r#"<pattern id="a"><rect fill="url(#b)"/></pattern><pattern id="b"><rect fill="url(#c)"/></pattern>
        <pattern id="c"><rect fill="url(#a)"/></pattern><rect fill="url(#a)"/>"#
    ));
    assert!(cycle(
        r#"<mask id="a"><rect fill="url(#b)"/></mask><pattern id="b"><rect mask="url(#a)"/></pattern>
        <rect mask="url(#a)"/>"#
    ));
    assert!(cycle(
        r#"<pattern id="a"><rect fill="url(#b)"/></pattern><pattern id="b"><rect stroke="url(#a)"/></pattern>
        <rect fill="url(#a)"/>"#
    ));
    assert!(cycle(
        r#"<clipPath id="a" clip-path="url(#b)"/><clipPath id="b" clip-path="url(#c)"/>
        <clipPath id="c" clip-path="url(#a)"/><rect clip-path="url(#a)"/>"#
    ));
    assert!(cycle(r##"<g id="g"><use href="#g"/></g>"##));
    assert!(cycle(
        r##"<linearGradient id="a" href="#b"/><linearGradient id="b" href="#a"/><rect fill="url(#a)"/>"##
    ));
    // usvg drops these references first, so they cost nothing.
    assert_eq!(
        price_of(r#"<pattern id="a"><rect fill="url(#a)"/></pattern><rect fill="url(#a)"/>"#),
        Ok(elements(4 + 1))
    );
    assert_eq!(
        price_of(
            r#"<pattern id="a"><rect fill="url(#b)"/></pattern><pattern id="b"><g><rect fill="url(#a)"/></g></pattern>
            <rect fill="url(#a)"/>"#
        ),
        // In place 1 + 2 + 3; the shape 1, a's rect 1 and b's content 2.
        Ok(elements(6 + 1 + 1 + 2))
    );
    assert_eq!(
        price_of(
            r##"<filter id="f"><feImage href="#r"/></filter><rect id="r" filter="url(#f)"/>"##
        ),
        // In place 1 + 2 + 1; the rect's filter: its image and the rect again.
        Ok(elements(4 + 1 + 1))
    );
    // A price taken while a reference was dropped is not reused elsewhere:
    // b seen from a lacks a, seen from the page it has it.
    let both = r#"<pattern id="a"><rect fill="url(#b)"/></pattern><pattern id="b"><rect fill="url(#a)"/></pattern>
        <rect fill="url(#a)"/><rect fill="url(#b)"/>"#;
    assert_eq!(price_of(both), Ok(elements(5 + (1 + 2) + (1 + 2))));
}

/// Runs `test` with room for the survey's deepest recursion in a debug build.
fn deep(test: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(test)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn nesting_and_work_are_bounded() {
    deep(nesting_and_work_are_bounded_deep);
}

fn nesting_and_work_are_bounded_deep() {
    let nested =
        |depth: usize| document(&format!("{}{}", "<g>".repeat(depth), "</g>".repeat(depth)));
    assert!(price(&parsed(&nested(MAX_DEPTH)), &none(), u64::MAX).is_ok());
    assert_eq!(
        price(&parsed(&nested(MAX_DEPTH + 1)), &none(), u64::MAX),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
    // Each reference followed is a level too.
    let mut chain = String::new();
    for level in 0..MAX_DEPTH {
        chain += &format!(
            r#"<mask id="m{level}"><rect mask="url(#m{})"/></mask>"#,
            level + 1
        );
    }
    chain += r#"<rect mask="url(#m0)"/>"#;
    assert_eq!(
        price_of(&chain),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
    // Exponential copies stop as soon as they pass the budget.
    let mut uses = String::from(r#"<g id="l0"><rect/></g>"#);
    for level in 1..=12 {
        uses += &format!(
            r#"<g id="l{level}">{}</g>"#,
            format!(r##"<use href="#l{}"/>"##, level - 1).repeat(10)
        );
    }
    assert_eq!(
        price(&parsed(&document(&uses)), &none(), 64 << 20),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
    // So does a long cascade, every element tested against every rule.
    let rules = "rect{fill:red}".repeat(64);
    let styled = document(&format!("<style>{rules}</style>{}", "<rect/>".repeat(64)));
    assert_eq!(
        price_within(&parsed(&styled), &none(), u64::MAX, 1024),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
    // And a selector that backtracks through every ancestor, cut off in
    // the middle of one match.
    let backtracking = document(&format!(
        "<style>x {} c{{fill:red}}</style>{}<c/>{}",
        "g ".repeat(12),
        "<g>".repeat(40),
        "</g>".repeat(40)
    ));
    assert_eq!(
        price_within(&parsed(&backtracking), &none(), u64::MAX, 1 << 20),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
    let simple = document("<style>g c{fill:red}</style><g><c/></g>");
    assert!(price_within(&parsed(&simple), &none(), u64::MAX, 1 << 20).is_ok());
}

#[test]
fn a_style_sheet_is_priced_before_it_is_parsed() {
    let sheet = |css: &str| document(&format!("<style>{css}</style><rect/>"));
    let mut counted = css::Sheet::default();
    css::count("a,b{x:1;y:2}", &mut counted).unwrap();
    assert_eq!(
        price(&parsed(&sheet("a,b{x:1;y:2}")), &none(), u64::MAX),
        Ok(DOCUMENT_BYTES + counted.bytes() + elements(3))
    );
    // Every selector of a list gets its own copy of the declarations.
    let bomb = sheet(&format!(
        "{}a{{{}}}",
        "a,".repeat(5000),
        "x:1;".repeat(5000)
    ));
    assert_eq!(
        price(&parsed(&bomb), &none(), 128 << 20),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
    let deep = sheet(&format!(
        "{}{{x:1}}",
        "a ".repeat(usize::try_from(css::MAX_NESTING).unwrap() + 1)
    ));
    assert_eq!(
        price(&parsed(&deep), &none(), u64::MAX),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
    // A sheet in another language is not parsed at all.
    let other = document(r#"<style type="text/less">a,b{x:1}</style>"#);
    assert_eq!(
        price(&parsed(&other), &none(), u64::MAX),
        Ok(DOCUMENT_BYTES + elements(2))
    );
}

#[test]
fn the_xml_tree_is_bounded_before_it_is_built() {
    let text = br#"<svg a="1"><g/>text</svg>"#;
    // Three `<` opening at most three nodes and three text nodes, one `=`
    // attribute and the root.
    assert_eq!(
        xml_bound(text, 0),
        (3 * 2 + 1 + 1) * XML_BYTES + text.len() as u64
    );
    assert_eq!(
        xml_bound(text, 10),
        (3 * 2 + 1 + 1 + 5) * XML_BYTES + text.len() as u64 + 10
    );
    let document = parsed(std::str::from_utf8(text).unwrap());
    // Root, svg, g and the text, and one attribute.
    assert_eq!(xml_bytes(&document), 5 * XML_BYTES);
    assert!(xml_bytes(&document) <= xml_bound(text, 0));
    // Values roxmltree normalizes are copies of their own.
    let escaped = parsed(r#"<svg a="&amp;x">t&amp;u</svg>"#);
    assert_eq!(xml_bytes(&escaped), 4 * XML_BYTES + 2 + 3);
}

#[test]
fn urls_hrefs_and_lengths_are_read_as_usvg_reads_them() {
    assert_eq!(
        urls("url(#a) url( '#b' ) url(\"#c\") url(x) url(#)").collect::<Vec<_>>(),
        ["a", "b", "c"]
    );
    let text = document(r##"<use href=" #x"/>"##);
    let document = parsed(&text);
    assert_eq!(
        tree::href(document.root_element().first_element_child().unwrap()),
        Some("x")
    );
    assert_eq!(length("2in", 12.0, 0.0), Some(192.0));
    assert_eq!(length("3em", 10.0, 0.0), Some(30.0));
    assert_eq!(length("50%", 12.0, 400.0), Some(200.0));
    assert_eq!(length("x", 12.0, 0.0), None);
    assert_eq!(font_size("200%", 12.0, 0.0), Some(24.0));
    assert_eq!(font_size("larger", 10.0, 0.0), Some(12.0));
    assert_eq!(font_size("xx-large", 10.0, 0.0), Some(32.0));
    assert_eq!(font_size("2em", 10.0, 0.0), Some(20.0));
    assert_eq!(spacing("normal", 10.0, 0.0), 0.0);
    assert_eq!(spacing("-2em", 10.0, 0.0), 20.0);
    assert_eq!(baseline_shift("sub", 10.0, 0.0), 10.0);
    assert_eq!(baseline_shift("baseline", 10.0, 0.0), 0.0);
    assert_eq!(baseline_shift(" -5 ", 10.0, 0.0), 5.0);
    assert_eq!(origin("left top", 10.0, 100.0), 0.0);
    assert_eq!(origin("center 10px", 10.0, 100.0), 110.0);
    assert_eq!(origin("bogus", 10.0, 100.0), 100.0);
    let view_box = ViewBox::from_str("0 0 10 20").unwrap();
    assert_eq!(viewport_scale(100.0, 100.0, &view_box), 10.0);
    assert_eq!(coarse(150.0), 256.0);
    assert_eq!(coarse(256.0), 256.0);
    assert_eq!(coarse(0.3), 0.5);
    assert_eq!(coarse(0.0), 0.0);
    assert!(coarse(f32::NAN).is_nan());
    assert!(coarse(1_048_577.0) >= 1_048_577.0);
    assert_eq!(
        place_key(Place::Moved { magnitude: 1.0 }),
        [2, 1f32.to_bits(), 0]
    );
}

#[test]
fn links_resolve_to_what_usvg_resolves_them_to() {
    // A pattern copies its content for each shape it paints.
    let dear = r#"width="1" height="1"><rect/><rect/><rect/></pattern>"#;
    let shapes = r#"<rect fill="url(#p)"/><rect fill="url(#p)"/>"#;
    let alone = price_of(&format!(r#"<pattern id="p" {dear}{shapes}"#)).unwrap();
    // usvg takes the last element it keeps with the id, so a decoy before
    // it, or one usvg drops, stands in for nothing; `xml:id` is an id.
    let cheap = r#"<pattern id="p" width="1" height="1"><rect/></pattern>"#;
    assert_eq!(
        price_of(&format!(r#"{cheap}<pattern id="p" {dear}{shapes}"#)),
        Ok(alone + elements(2))
    );
    assert_eq!(
        price_of(&format!(
            r#"<x:g xmlns:x="urn:x">{cheap}</x:g><pattern id="p" {dear}{shapes}"#
        )),
        Ok(alone + elements(3))
    );
    assert_eq!(
        price_of(&format!(r#"{cheap}<pattern xml:id="p" {dear}{shapes}"#)),
        Ok(alone + elements(2))
    );
    // A `use` copies the first element of the XML with the id, and nothing
    // when usvg does not know it.
    let used = |first: &str| {
        price_of(&format!(
            r##"{first}<g id="u"><rect/><rect/><rect/></g><use href="#u"/>"##
        ))
    };
    // The root, what lies in place, and the copy.
    assert_eq!(used(""), Ok(elements(1 + 4 + 1 + 4)));
    assert_eq!(
        used(r#"<g id="u"><rect/></g>"#),
        Ok(elements(1 + 2 + 4 + 1 + 2))
    );
    assert_eq!(
        used(r#"<x:g xmlns:x="urn:x" id="u"><rect/></x:g>"#),
        Ok(elements(1 + 2 + 4 + 1))
    );
}

#[test]
fn properties_and_templates_are_read_from_what_usvg_keeps() {
    // usvg reads the first attribute of a property in the namespaces it
    // copies.
    let pattern = r#"<pattern id="p" width="1" height="1"><rect/><rect/></pattern>"#;
    let painted = |attributes: &str| price_of(&format!(r#"{pattern}<rect {attributes}/>"#));
    let none = painted(r#"fill="none""#).unwrap();
    let svg = r#"xmlns:s="http://www.w3.org/2000/svg""#;
    assert_eq!(
        painted(&format!(r#"{svg} s:fill="url(#p)" fill="none""#)),
        Ok(none + elements(2))
    );
    assert_eq!(
        painted(&format!(r#"{svg} fill="none" s:fill="url(#p)""#)),
        Ok(none)
    );
    assert_eq!(painted(r#"xml:fill="url(#p)""#), Ok(none + elements(2)));
    // A pattern takes its template's content when usvg keeps none of its
    // own, and a gradient its template's stops.
    let foreign = r#"<x:rect xmlns:x="urn:x"/>"#;
    let template = |own: &str| {
        price_of(&format!(
            r##"<pattern id="t" width="1" height="1"><rect/><rect/><rect/></pattern><pattern id="p" href="#t">{own}</pattern><rect fill="url(#p)"/>"##
        ))
    };
    // The root and seven in place, and the content the shape copies.
    assert_eq!(template(foreign), Ok(elements(8 + 3)));
    assert_eq!(template("<rect/>"), Ok(elements(8 + 1)));
    let stops = |own: &str| {
        price_of(&format!(
            r##"<linearGradient id="t"><stop/><stop/></linearGradient><linearGradient id="g" href="#t">{own}</linearGradient><rect fill="url(#g)"/>"##
        ))
    };
    assert_eq!(
        stops(r#"<x:stop xmlns:x="urn:x"/>"#),
        Ok(elements(7) + 2 * STOP_BYTES)
    );
    assert_eq!(stops("<stop/>"), Ok(elements(7) + STOP_BYTES));
}

#[test]
fn a_tref_copies_its_text_wherever_usvg_parses_it() {
    let source = r#"<text id="t">ab<tspan>c</tspan></text>"#;
    let with = |inner: &str| price_of(&format!("{source}<text>{inner}</text>")).unwrap();
    // Laid out, the copy holds clusters like the text it copies, and the
    // copy itself.
    assert_eq!(
        with(r##"<tref href="#t"/>"##),
        with("<tspan>abc</tspan>") + 3 + DECLARATION_BYTES
    );
    // Nothing is copied from an element no one has, or one usvg does not
    // know.
    assert_eq!(with(r##"<tref href="#none"/>"##), with("<tspan/>"));
    let unknown =
        format!(r##"<x:g xmlns:x="urn:x" id="x">ab</x:g>{source}<text><tref href="#x"/></text>"##);
    let known = format!(r#"<x:g xmlns:x="urn:x" id="x">ab</x:g>{source}<text><tspan/></text>"#);
    assert_eq!(price_of(&unknown), price_of(&known));
    // In a resource no one names, the copy is parsed all the same.
    let unused = |inner: &str| {
        price_of(&format!("{source}<pattern><text>{inner}</text></pattern>")).unwrap()
    };
    assert_eq!(
        unused(r##"<tref href="#t"/>"##),
        unused("<tspan/>") + 3 + DECLARATION_BYTES
    );
    // Outside text, a `tref` copies nothing.
    assert_eq!(
        price_of(&format!(r##"{source}<tref href="#t"/>"##)),
        price_of(&format!("{source}<g/>"))
    );
    // usvg searches the XML from its start for what each copies, then
    // reads it: here the root, the `svg`, two groups and the text, and the
    // text and its node, seven tests each.
    let searched = document(&format!(
        r#"<g/><g/><text id="t">a</text><text>{}</text>"#,
        r##"<tref href="#t"/>"##.repeat(10)
    ));
    let document = parsed(&searched);
    assert!(price_within(&document, &none(), u64::MAX, 70).is_ok());
    assert_eq!(
        price_within(&document, &none(), u64::MAX, 69),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
}

/// Fonts with `a` and `b` in one face.
fn alpha() -> Arc<Database> {
    database(
        vec![font(
            "Alpha",
            &[('a', Outline::Polygon(4)), ('b', Outline::Polygon(4))],
            &[],
        )],
        "Alpha",
    )
}

/// The time laying out the text of a document holding `body` takes, with
/// `fonts`.
fn laying_out(body: &str, fonts: &Arc<Database>) -> Result<u64, ProviderError> {
    let text = document(body);
    let document = parsed(&text);
    let mut survey = surveying_with(&document, fonts);
    survey.element(document.root_element(), Inherited::default(), 0)?;
    Ok(survey.layouts.values().sum())
}

#[test]
fn every_span_shapes_its_whole_chunk() {
    use text::{FACE_NANOS as FACE, QUAD_NANOS as QUAD, SHAPE_NANOS as SHAPE};
    let fonts = alpha();
    let nanos = |body: &str| laying_out(body, &fonts).unwrap();
    // One chunk of four characters in two spans, each shaping all four.
    assert_eq!(
        nanos("<text>ab<tspan>ab</tspan></text>"),
        2 * 4 * SHAPE + 4 * 4 * QUAD
    );
    // A position starts a chunk: two of two, each shaped by one span.
    assert_eq!(
        nanos(r#"<text>ab<tspan x="5">ab</tspan></text>"#),
        2 * (2 * SHAPE + 2 * 2 * QUAD)
    );
    // A list places as many characters as it has values.
    assert_eq!(
        nanos(r#"<text x="1 2 3 4">abab</text>"#),
        4 * (SHAPE + QUAD)
    );
    assert_eq!(
        nanos(r#"<text y="1 2">abab</text>"#),
        (SHAPE + QUAD) + 3 * (SHAPE + 3 * QUAD)
    );
    // A text path starts a chunk, and so does the character after it.
    assert_eq!(
        nanos(r##"<path id="p" d="M0 0 L9 0"/><text>a<textPath href="#p">b</textPath>a</text>"##),
        3 * (SHAPE + QUAD)
    );
    // A character the family lacks makes a span search every face, and
    // shape again with one that has it.
    let two = database(
        vec![
            font("Alpha", &[('a', Outline::Polygon(4))], &[]),
            font("Beta", &[('b', Outline::Polygon(4))], &[]),
        ],
        "Alpha",
    );
    assert_eq!(
        laying_out("<text>ab</text>", &two),
        Ok(2 * 2 * SHAPE + 2 * FACE + 2 * 2 * QUAD)
    );
    // Without fonts nothing is shaped.
    assert_eq!(
        laying_out("<text>ab<tspan>ab</tspan></text>", &none()),
        Ok(0)
    );
}

#[test]
fn laying_out_too_long_is_refused_for_every_copy_conversion_makes() {
    let fonts = alpha();
    let deadline = Err(ProviderError::LimitExceeded(Limit::Deadline));
    let price = |body: &str| converting_with(&document(body), &fonts).map(|_| ());
    // 512 spans each shaping a chunk of 1,024 characters.
    let spans = "<tspan>aa</tspan>".repeat(512);
    assert_eq!(price(&format!("<text>{spans}</text>")), deadline);
    // In chunks of their own, the same spans are quick.
    let placed = r#"<tspan x="0">aa</tspan>"#.repeat(512);
    assert_eq!(price(&format!("<text>{placed}</text>")), Ok(()));
    // A text an eighth of the limit, copied by `use`, by a marker at every
    // vertex and by a pattern for every glyph it paints.
    let costly = format!("<text>{}</text>", "<tspan>aa</tspan>".repeat(64));
    let used = |copies: usize| {
        price(&format!(
            r##"<defs><g id="t">{costly}</g></defs>{}"##,
            r##"<use href="#t"/>"##.repeat(copies)
        ))
    };
    assert_eq!(used(10), Ok(()));
    assert_eq!(used(70), deadline);
    let marked = |vertices: usize| {
        let points: String = (0..vertices).map(|x| format!("{x} 0 ")).collect();
        price(&format!(
            r#"<marker id="m">{costly}</marker><polyline points="{points}" marker-mid="url(#m)"/>"#
        ))
    };
    assert_eq!(marked(5), Ok(()));
    assert_eq!(marked(80), deadline);
    let glyphs = |count: usize| {
        price(&format!(
            r#"<pattern id="p" width="1" height="1">{costly}</pattern><text fill="url(#p)">{}</text>"#,
            "a".repeat(count)
        ))
    };
    assert_eq!(glyphs(5), Ok(()));
    assert_eq!(glyphs(80), deadline);
}

#[test]
fn every_copy_of_a_stroke_is_stroked_again() {
    let wave: String = (0..100).map(|_| " c 1 3 4 -3 6 0").collect();
    let spent = |copies: usize| {
        let text = document(&format!(
            r##"<defs><path id="w" d="M0 0{wave}" stroke="red" stroke-width="1000"/></defs>{}"##,
            r##"<use href="#w"/>"##.repeat(copies)
        ));
        let document = parsed(&text);
        let mut survey = surveying(&document);
        survey
            .element(document.root_element(), Inherited::default(), 0)
            .map(|_| survey.nanos)
    };
    let one = spent(1).unwrap();
    let each = spent(2).unwrap() - one;
    // The path in place and each copy are stroked alike.
    assert_eq!(one, 2 * each);
    assert!(each >= 1000 * STROKE_NANOS);
    assert_eq!(spent(3), Ok(one + 2 * each));
    let copies = usize::try_from(MAX_NANOS / each).unwrap();
    assert_eq!(
        spent(copies),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
}
