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

/// What each span holds: itself, and its copy of usvg's default family
/// list, Times New Roman alone.
const DEFAULT_SPAN: u64 = SPAN_BYTES + NAME_BYTES + "Times New Roman".len() as u64;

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
fn paints_are_copied_per_shape_and_per_span_as_usvg_cascades_them() {
    let base = elements(6);
    let painted = |body: &str| price_of(&format!("{PATTERN}{body}")).map(|price| price - base);
    assert_eq!(painted(r#"<rect fill="url(#p)"/>"#), Ok(elements(1 + 3)));
    // Inherited by each shape, through `use` too.
    assert_eq!(
        painted(r#"<g stroke="url('#p')"><rect/><rect/></g>"#),
        Ok(elements(1 + 2 * 4))
    );
    // The `use` converts its own fill, which usvg keeps in its cache.
    assert_eq!(
        painted(r##"<rect id="r"/><use href="#r" fill="url(#p)"/>"##),
        Ok(elements(1 + 1 + 4 + 3))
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
    // With no faces usvg keeps a text's paint only in its chunks, here one.
    assert_eq!(
        painted(r#"<text fill="url(#p)">abcd</text>"#),
        Ok(elements(1 + 3) + TEXT_BYTES + 4 * CLUSTER_BYTES + DEFAULT_SPAN + text_nodes(&["abcd"]))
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
fn text_paints_are_copied_per_span_decoration_and_outline() {
    let alpha = database(
        vec![font(
            "Alpha",
            &[('a', Outline::Polygon(6)), ('b', Outline::Round(8))],
            &[],
        )],
        "Alpha",
    );
    // The copies of a three-rect pattern a text holds, against a paint
    // that links nothing.
    let copies = |fonts: &Arc<Database>, around: &str, text: &str| {
        let of = |paint: &str| {
            converting_with(
                &document(&format!(
                    r#"{PATTERN}<g {around}><text fill="{paint}" {text}</text></g>"#
                )),
                fonts,
            )
            .unwrap()
        };
        let extra = of("url(#p)") - of("url(#z)");
        assert_eq!(extra % elements(3), 0, "{around} {text}");
        extra / elements(3)
    };
    // Each span's chunk and laid-out span, its outlines, which may be a
    // path per glyph, and each decoration's style twice and path once.
    assert_eq!(copies(&alpha, "", ">abab"), 2 + 4);
    assert_eq!(copies(&alpha, "", r#"x="0 1 2 3">abab"#), 2 * 4 + 4);
    assert_eq!(
        copies(&alpha, r#"text-decoration="underline""#, ">abab"),
        2 * 2 + 4 + 1
    );
    assert_eq!(
        copies(&alpha, r#"text-decoration="underlines""#, ">abab"),
        2 + 4
    );
    assert_eq!(
        copies(
            &alpha,
            r#"style="text-decoration:underline overline line-through""#,
            r#"x="0 1">abab"#
        ),
        2 * 2 * 4 + 4 + 2 * 3
    );
    // A span copies what it inherits, and its text holds it again.
    assert_eq!(
        copies(&alpha, "", ">ab<tspan>ab</tspan>"),
        (2 * 2 + 4) + (2 + 2)
    );
    // With no faces, only each chunk and its decorations' styles.
    assert_eq!(copies(&none(), "", ">abab"), 1);
    assert_eq!(copies(&none(), "", r#"x="0 1 2 3">abab"#), 4);
    assert_eq!(
        copies(
            &none(),
            r#"text-decoration="underline""#,
            r#"x="0 1 2 3">abab"#
        ),
        2 * 4
    );
}

#[test]
fn markers_are_copied_at_every_vertex_they_may_take() {
    let marker = r#"<defs><marker id="m"><rect/><rect/></marker></defs>"#;
    let base = elements(5);
    let marked = |body: &str| price_of(&format!("{marker}{body}")).map(|price| price - base);
    // Two segments, a subpath and the two ends: five mid-markers of two
    // rects, which share the clip path usvg makes for each marker.
    assert_eq!(
        marked(r#"<path marker-mid="url(#m)" d="M0 0 L10 10 L20 0"/>"#),
        Ok(elements(1 + 5 * 2) + 3 * POINT_BYTES + CLIP_BYTES)
    );
    assert_eq!(
        marked(r#"<line style="marker: url(#m)"/>"#),
        Ok(elements(1 + (1 + 4 + 1) * 2) + 3 * copy("url(#m)") + 3 * CLIP_BYTES)
    );
    assert_eq!(
        marked(r#"<polygon marker-start="url(#m)" marker-end="url(#m)" points="0,0 1,1 2,0"/>"#),
        Ok(elements(1 + 2 * 2) + 3 * POINT_BYTES + 2 * CLIP_BYTES)
    );
    // A marker inherited by its own content is skipped there, as usvg does.
    let inherited = r#"<svg xmlns="http://www.w3.org/2000/svg" marker-end="url(#m)">
        <defs><marker id="m"><path d="M0 0"/></marker></defs><line/></svg>"#;
    // svg, defs, marker and path; the line and the one path it copies.
    assert_eq!(
        converting(inherited),
        Ok(elements(4 + 1 + 1) + POINT_BYTES + CLIP_BYTES)
    );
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
        Ok(elements(9 + 1 + 3 + 1 + 3) + stroking(&line, PEN, HERE) + CLIP_BYTES)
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
        Ok(elements(2)
            + 4 * CLUSTER_BYTES
            + DEFAULT_SPAN
            + 2 * (a + b)
            + drawn
            + text_nodes(&["abab"]))
    );
    // Each span draws its own characters and keeps its own family list;
    // glyphs are cached once.
    assert_eq!(
        text("<text>ab<tspan>ba</tspan></text>"),
        Ok(elements(3)
            + 4 * CLUSTER_BYTES
            + 2 * DEFAULT_SPAN
            + 2 * (a + b)
            + drawn
            + text_nodes(&["ab", "ba"]))
    );
    assert_eq!(
        text("<text><a>ab</a></text>"),
        Ok(elements(3) + 2 * CLUSTER_BYTES + DEFAULT_SPAN + a + b + drawn + text_nodes(&["ab"]))
    );
    // What no face has is drawn as the family's `.notdef`, a square.
    let notdef = 5 * OUTLINE_SEGMENT_BYTES;
    assert_eq!(
        text("<text>z</text>"),
        Ok(elements(2)
            + TEXT_BYTES
            + CLUSTER_BYTES
            + DEFAULT_SPAN
            + notdef
            + GLYPH_BYTES
            + notdef
            + SHAPING_BYTES
            + text_nodes(&["z"]))
    );
    // Without fonts nothing is drawn or shaped, though the list is kept;
    // outside `text`, nothing at all.
    assert_eq!(
        price_of("<text>abab</text>"),
        Ok(elements(2) + TEXT_BYTES + 4 * CLUSTER_BYTES + DEFAULT_SPAN + text_nodes(&["abab"]))
    );
    assert_eq!(text("<tspan>ab</tspan><a>ab</a>"), Ok(elements(3)));
    // A text path holds another copy of the path it follows.
    let along = text(
        r##"<path id="p" d="M0 0 L5 0 L9 9"/><text><textPath href="#p">ab</textPath></text>"##,
    );
    assert_eq!(
        along,
        Ok(elements(4)
            + 2 * 3 * POINT_BYTES
            + 2 * CLUSTER_BYTES
            + DEFAULT_SPAN
            + a
            + b
            + drawn
            + text_nodes(&["ab"]))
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
    let family = glyphs.query(None).0;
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

/// What usvg's tree holds for text nodes of `texts`.
fn text_nodes(texts: &[&str]) -> u64 {
    texts
        .iter()
        .map(|text| TEXT_NODE_BYTES + 2 * text.len() as u64)
        .sum()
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
    let mut inherited = survey.hands(Inherited::default(), node).unwrap();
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
    let mut declarations = Vec::new();
    for attribute in node.attributes() {
        declare(
            &mut declarations,
            attribute.name(),
            attribute.value(),
            false,
            true,
        );
    }
    settle(&declarations, Ancestry::None).map(|outcome| match outcome {
        Outcome::Fixed(value) => Some(value),
        _ => None,
    })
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
    // Two primitives with the two copies of each one's generated result
    // name, the rect the image renders, and the filter the function
    // builds.
    assert_eq!(
        with(r#"<g filter="url(#f) blur(2px)"/>"#),
        Ok(elements(1 + 2 + 1) + 2 * 2 * RESULT_NAME_BYTES + FILTER_FUNCTION_BYTES)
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
        // In place 1 + 2 + 1; the rect's filter: its image and the rect
        // again, and its result name twice.
        Ok(elements(4 + 1 + 1) + 2 * RESULT_NAME_BYTES)
    );
    // A price taken while a reference was dropped is reused only while
    // what decided the drop stays open:
    // b seen from a lacks a, seen from the page it has it.
    let both = r#"<pattern id="a"><rect fill="url(#b)"/></pattern><pattern id="b"><rect fill="url(#a)"/></pattern>
        <rect fill="url(#a)"/><rect fill="url(#b)"/>"#;
    assert_eq!(price_of(both), Ok(elements(5 + (1 + 2) + (1 + 2))));
    // Nor under the same frame by another edge: usvg breaks c's fill back
    // from a, but c's stroke into a, filled back with c, recurses forever.
    let mixed = r#"<pattern id="c"><rect fill="url(#a)"/><rect stroke="url(#a)"/></pattern><pattern id="a"><rect fill="url(#c)"/></pattern>
        <rect fill="url(#c)"/>"#;
    assert!(matches!(price_of(mixed), Err(ProviderError::Corrupt(_))));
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
    // Exponential copies stop as soon as they pass a limit: the searches
    // usvg makes of what each `use` names pass the deadline before the
    // copies are added up.
    let mut uses = String::from(r#"<g id="l0"><rect/></g>"#);
    for level in 1..=12 {
        uses += &format!(
            r#"<g id="l{level}">{}</g>"#,
            format!(r##"<use href="#l{}"/>"##, level - 1).repeat(10)
        );
    }
    assert_eq!(
        price(&parsed(&document(&uses)), &none(), 64 << 20),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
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
    // usvg scales the parent's size for the absolute keywords too.
    assert_eq!(
        font_size("xx-large", 10.0, 0.0),
        Some(10.0 * 1.2f32.powi(3))
    );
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
    // The root and six in place, without the foreign one usvg drops, and
    // the content the shape copies.
    assert_eq!(template(foreign), Ok(elements(7 + 3)));
    assert_eq!(template("<rect/>"), Ok(elements(8 + 1)));
    let stops = |own: &str| {
        price_of(&format!(
            r##"<linearGradient id="t"><stop/><stop/></linearGradient><linearGradient id="g" href="#t">{own}</linearGradient><rect fill="url(#g)"/>"##
        ))
    };
    assert_eq!(
        stops(r#"<x:stop xmlns:x="urn:x"/>"#),
        Ok(elements(6) + 2 * STOP_BYTES)
    );
    assert_eq!(stops("<stop/>"), Ok(elements(7) + STOP_BYTES));
}

#[test]
fn a_tref_copies_its_text_wherever_usvg_parses_it() {
    let source = r#"<text id="t">ab<tspan>c</tspan></text>"#;
    let with = |inner: &str| price_of(&format!("{source}<text>{inner}</text>")).unwrap();
    // Laid out, the copy holds clusters like the text it copies, and the
    // copy itself is a text node like the span's.
    assert_eq!(with(r##"<tref href="#t"/>"##), with("<tspan>abc</tspan>"));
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
        unused("<tspan>abc</tspan>")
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

/// Nanoseconds kurbo may take measuring a segment whose control polygon
/// lies in `octave` against usvg's accuracy, and placing a glyph on a path
/// whose longest segment lies there.
fn measuring(octave: usize) -> (u64, u64) {
    let node = text::NODES_MARGIN * text::NODE_NANOS;
    let steps = octave as u64 + 3;
    (
        u64::from(text::ARCLEN_NODES[octave]) * node,
        u64::from(text::INVERSE_NODES[octave]) * node + steps * text::STEP_NANOS,
    )
}

/// What measuring and placing a glyph on `M0 0 L9 0` take at scale 1. The
/// survey allows usvg's accuracy down to a quarter unit, twice the scale
/// for rounding, and a polygon's length in the path's units up to `sqrt(2)`
/// times its larger coordinate's bound, so octave 3, 9 long, counts as
/// octave 3 + ceil(log2(4 sqrt(2))) = 6.
fn nine() -> (u64, u64) {
    measuring(6)
}

/// The same for a segment 1 long, octave 0 counted as 3.
fn one() -> (u64, u64) {
    measuring(3)
}

#[test]
fn every_span_shapes_its_whole_chunk() {
    use text::{
        ALONG_NANOS as ALONG, FACE_NANOS as FACE, FAMILY_NANOS as FAMILY, NAME_NANOS as NAME,
        QUAD_NANOS as QUAD, SHAPE_NANOS as SHAPE,
    };
    let fonts = alpha();
    let nanos = |body: &str| laying_out(body, &fonts).unwrap();
    // Each span reads usvg's default list, Times New Roman, and each element
    // queries it once, comparing that name and the serif one with the face.
    let lists = |spans: u64, elements: u64| spans * NAME + elements * 2 * FAMILY;
    // One chunk of four characters in two spans, each shaping all four.
    assert_eq!(
        nanos("<text>ab<tspan>ab</tspan></text>"),
        2 * 4 * SHAPE + 4 * 4 * QUAD + lists(2, 2)
    );
    // A position starts a chunk: two of two, each shaped by one span.
    assert_eq!(
        nanos(r#"<text>ab<tspan x="5">ab</tspan></text>"#),
        2 * (2 * SHAPE + 2 * 2 * QUAD) + lists(2, 2)
    );
    // A list places as many characters as it has values.
    assert_eq!(
        nanos(r#"<text x="1 2 3 4">abab</text>"#),
        4 * (SHAPE + QUAD) + lists(4, 1)
    );
    assert_eq!(
        nanos(r#"<text y="1 2">abab</text>"#),
        (SHAPE + QUAD) + 3 * (SHAPE + 3 * QUAD) + lists(2, 1)
    );
    // A text path starts a chunk, and so does the character after it; the
    // chunk along it measures its one segment and places its glyph on it.
    let (measured, placed) = nine();
    assert_eq!(
        nanos(r##"<path id="p" d="M0 0 L9 0"/><text>a<textPath href="#p">b</textPath>a</text>"##),
        3 * (SHAPE + QUAD) + lists(3, 2) + measured + placed + ALONG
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
        Ok(2 * 2 * SHAPE + 2 * FACE + 2 * 2 * QUAD + NAME + 2 * 2 * FAMILY)
    );
    // Without fonts nothing is shaped, though each span reads its list.
    assert_eq!(
        laying_out("<text>ab<tspan>ab</tspan></text>", &none()),
        Ok(2 * NAME)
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

/// `count` faces of the family Alpha, with `a` and `b`, the serif family
/// `serif`.
fn faces(count: usize, serif: &str) -> Arc<Database> {
    let alpha = font(
        "Alpha",
        &[('a', Outline::Polygon(4)), ('b', Outline::Polygon(4))],
        &[],
    );
    database(vec![alpha; count], serif)
}

/// A `font-family` list of `count` names no face has.
fn unknown(count: usize) -> String {
    (0..count)
        .map(|index| format!("f{index}"))
        .collect::<Vec<_>>()
        .join(",")
}

#[test]
fn a_font_family_list_is_compared_with_every_face_for_each_text_element() {
    use text::{FAMILY_NANOS as FAMILY, NAME_NANOS as NAME};
    let fonts = faces(32, "Alpha");
    let names = unknown(1000);
    let nanos = |list: &str, texts: usize| {
        laying_out(
            &format!(
                r#"<g font-family="{list}">{}</g>"#,
                "<text>ab</text>".repeat(texts)
            ),
            &fonts,
        )
        .unwrap()
    };
    // Each text element queries the list once, comparing every name before
    // Alpha with all 32 faces, at a nanosecond or more each.
    let queried = nanos(&format!("{names},Alpha"), 10) - nanos("Alpha", 10);
    assert!(queried >= 10 * 1000 * 32, "{queried}");
    assert_eq!(queried, 10 * 1000 * (32 * FAMILY + NAME));
    // Every span reads the list, but an element's spans share one query.
    let placed = |list: &str| {
        laying_out(
            &format!(r#"<text font-family="{list}" x="1 2">ab</text>"#),
            &fonts,
        )
        .unwrap()
    };
    assert_eq!(
        placed(&format!("{names},Alpha")) - placed("Alpha"),
        2 * 1000 * NAME + 1000 * 32 * FAMILY
    );
    // A list no name of which has faces is queried again for every span,
    // here 2,048 of a text element placing each character.
    let lost = faces(32, "Missing");
    // Here every name, the serif family's too, is compared for each span.
    assert_eq!(
        laying_out(
            &format!(r#"<text font-family="{names}" x="1 2">ab</text>"#),
            &lost
        ),
        Ok(2 * (1000 * NAME + 1001 * 32 * FAMILY))
    );
    let placed: String = (0..2048).map(|x| format!("{x} ")).collect();
    let spans = |names: usize| {
        converting_with(
            &document(&format!(
                r#"<text font-family="{}" x="{placed}">{}</text>"#,
                unknown(names),
                "a".repeat(2048)
            )),
            &lost,
        )
        .map(|_| ())
    };
    assert_eq!(spans(100), Ok(()));
    assert_eq!(
        spans(100_000),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
}

#[test]
fn every_span_keeps_its_own_copy_of_its_font_family_list() {
    let names = unknown(1000);
    let price = |list: &str, body: &str| {
        price_of(&format!(r#"<g font-family="{list}">{body}</g>"#)).unwrap()
    };
    let kept = |body: &str| price(&names, body) - price("serif", body);
    let each = 1000 * std::mem::size_of::<svgtypes::FontFamily>() as u64;
    // Ten text elements, a span each, without fonts.
    let texts = "<text>ab</text>".repeat(10);
    assert!(kept(&texts) >= 10 * each, "{}", kept(&texts));
    // A text node is a span in every chunk it runs into.
    let placed = r#"<text x="1 2 3 4 5 6 7 8 9 10">abababababab</text>"#;
    assert!(kept(placed) >= 10 * each, "{}", kept(placed));
    // Each copy holds a name and its text; `serif` holds no text.
    let text = (names.len() - 999) as u64;
    assert_eq!(kept(&texts), 10 * (999 * NAME_BYTES + text));
    assert_eq!(kept(placed), kept(&texts));
    // The text a `tref` copies is one span, however many nodes it joins.
    let copied = r##"<text id="t">a<tspan>b</tspan>a</text><text><tref href="#t"/></text>"##;
    let joined = r#"<text id="t">a<tspan>b</tspan>a</text><text><tspan>aba</tspan></text>"#;
    assert_eq!(kept(copied), kept(joined));
}

#[test]
fn a_text_path_measures_every_segment_and_checks_every_glyph_against_each() {
    let fonts = alpha();
    let along = |segments: usize, characters: usize| {
        laying_out(
            &format!(
                r##"<path id="p" d="M0 0{}"/><text><textPath href="#p">{}</textPath></text>"##,
                " h1".repeat(segments),
                "a".repeat(characters)
            ),
            &fonts,
        )
        .unwrap()
    };
    // A nanosecond or more per segment per glyph.
    let checked = along(10_000, 100) - along(1, 100);
    assert!(checked >= 9_999 * 100, "{checked}");
    let (measured, placed) = one();
    assert_eq!(checked, 9_999 * (measured + 100 * text::ALONG_NANOS));
    // Placing a glyph costs by the longest segment, besides shaping it.
    assert_eq!(
        along(1, 101) - along(1, 100),
        text::SHAPE_NANOS + (101 * 101 - 100 * 100) * text::QUAD_NANOS + placed + text::ALONG_NANOS
    );
    // Each chunk measures the path it follows; usvg follows only a text
    // element's own text paths.
    let paths = r#"<path id="p" d="M0 0 L9 0"/><path id="q" d="M0 0 L1 0 L2 0 L3 0"/>"#;
    let followed = |inner: &str| {
        let nanos = |to: &str, other: &str| {
            let inner = inner.replace("#p", to).replace("#q", other);
            laying_out(&format!("{paths}<text>{inner}</text>"), &fonts).unwrap()
        };
        nanos("#p", "#q") - nanos("#none", "#none")
    };
    let ((nine, on_nine), (one, on_one)) = (nine(), one());
    assert_eq!(
        followed(r##"<textPath href="#p">ab</textPath>a<textPath href="#q">aba</textPath>"##),
        (nine + 2 * (on_nine + text::ALONG_NANOS))
            + (3 * one + 3 * (on_one + 3 * text::ALONG_NANOS))
    );
    assert_eq!(
        followed(r##"<tspan><textPath href="#q">aba</textPath></tspan>"##),
        0
    );
    // Too many of both is refused.
    let price = |segments: usize, characters: usize| {
        converting_with(
            &document(&format!(
                r##"<path id="p" d="M0 0{}"/><text><textPath href="#p">{}</textPath></text>"##,
                "h1".repeat(segments),
                "a".repeat(characters)
            )),
            &fonts,
        )
        .map(|_| ())
    };
    assert_eq!(price(1000, 20_000), Ok(()));
    assert_eq!(
        price(500_000, 20_000),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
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
    assert!(one >= 2 * 1000 * STROKE_NANOS);
    assert!(each >= 1000 * STROKE_NANOS);
    assert_eq!(spent(3), Ok(one + 2 * each));
    let copies = usize::try_from(MAX_NANOS / each).unwrap();
    assert_eq!(
        spent(copies),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
}

/// The scale of each text's absolute transform in `text` as usvg measures
/// its paths at: `sqrt(sx * sy)`, at least 1, for every text usvg lays out,
/// resources' included.
fn usvg_scales(text: &str, fonts: &Arc<Database>) -> Vec<f32> {
    use resvg::usvg;
    fn walk(group: &usvg::Group, scales: &mut Vec<f32>) {
        for node in group.children() {
            match node {
                usvg::Node::Group(group) => walk(group, scales),
                usvg::Node::Text(text) => {
                    let (sx, sy) = text.abs_transform().get_scale();
                    scales.push((sx * sy).sqrt().max(1.0));
                }
                usvg::Node::Path(_) | usvg::Node::Image(_) => {}
            }
        }
    }
    let options = usvg::Options {
        fontdb: Arc::clone(fonts),
        ..usvg::Options::default()
    };
    let tree = usvg::Tree::from_str(text, &options).unwrap();
    let mut scales = Vec::new();
    walk(tree.root(), &mut scales);
    for clip in tree.clip_paths() {
        walk(clip.root(), &mut scales);
    }
    for mask in tree.masks() {
        walk(mask.root(), &mut scales);
    }
    for pattern in tree.patterns() {
        walk(pattern.root(), &mut scales);
    }
    for filter in tree.filters() {
        for primitive in filter.primitives() {
            if let usvg::filter::Kind::Image(image) = primitive.kind() {
                walk(image.root(), &mut scales);
            }
        }
    }
    scales
}

/// The bounds the survey measures each text's paths at in `text`, `None`
/// where it cannot bound one.
fn survey_scales(text: &str, fonts: &Arc<Database>) -> Vec<Option<f32>> {
    let document = parsed(text);
    let mut survey = surveying_with(&document, fonts);
    survey
        .element(document.root_element(), Inherited::default(), 0)
        .unwrap();
    survey
        .layouts
        .keys()
        .map(|&(_, _, accuracy)| accuracy.map(f32::from_bits))
        .collect()
}

#[test]
fn text_paths_are_measured_at_a_scale_no_finer_than_usvg_measures_them_at() {
    let fonts = alpha();
    let svg = |attributes: &str, body: &str| {
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" font-family="Alpha" width="100" height="100" {attributes}>{body}</svg>"#
        )
    };
    let cases = [
        ("plain", svg("", "<text>ab</text>")),
        (
            "root view box",
            svg(r#"viewBox="0 0 1 1""#, "<text>ab</text>"),
        ),
        (
            "root transform",
            svg(r#"transform="scale(3)""#, "<text>ab</text>"),
        ),
        (
            "root both",
            svg(
                r#"viewBox="0 0 10 10" transform="scale(3)""#,
                "<text>ab</text>",
            ),
        ),
        (
            "groups",
            svg(
                "",
                r#"<g transform="scale(5)"><g transform="rotate(30) scale(2)"><text>ab</text></g></g>"#,
            ),
        ),
        ("own", svg("", r#"<text transform="scale(9)">ab</text>"#)),
        (
            "use",
            svg(
                "",
                r##"<defs><text id="t">ab</text></defs><use href="#t" x="3" transform="scale(4)"/>"##,
            ),
        ),
        (
            "use group",
            svg(
                "",
                r##"<defs><g id="t" transform="scale(2)"><text>ab</text></g></defs><use href="#t" transform="scale(4)"/>"##,
            ),
        ),
        (
            "use use",
            svg(
                "",
                r##"<defs><text id="t">ab</text><use id="u" href="#t" transform="scale(2)"/></defs><use href="#u" transform="scale(3)"/>"##,
            ),
        ),
        (
            "svg",
            svg(
                "",
                r#"<svg transform="scale(2)" overflow="visible"><text>ab</text></svg>"#,
            ),
        ),
        (
            "svg clipped",
            svg(
                "",
                r#"<svg transform="scale(2)" width="50" height="50"><text>ab</text></svg>"#,
            ),
        ),
        (
            "svg view box",
            svg(
                "",
                r#"<svg width="100" height="100" viewBox="0 0 1 1"><text>ab</text></svg>"#,
            ),
        ),
        (
            "svg view box transform",
            svg(
                "",
                r#"<svg width="100" height="100" viewBox="0 0 1 1" transform="scale(2)" overflow="visible"><text>ab</text></svg>"#,
            ),
        ),
        (
            "symbol",
            svg(
                "",
                r##"<symbol id="s" viewBox="0 0 1 1"><text>ab</text></symbol><use href="#s" width="50" height="50"/>"##,
            ),
        ),
        (
            "symbol transform",
            svg(
                "",
                r##"<symbol id="s" viewBox="0 0 1 1"><text>ab</text></symbol><use href="#s" width="50" height="50" transform="scale(2)"/>"##,
            ),
        ),
        (
            "use svg",
            svg(
                "",
                r##"<defs><svg id="s" viewBox="0 0 1 1" transform="scale(2)"><text>ab</text></svg></defs><use href="#s" width="8" height="8" transform="scale(3)"/>"##,
            ),
        ),
        (
            "switch",
            svg(
                "",
                r#"<switch><g transform="scale(2)"><text>ab</text></g></switch>"#,
            ),
        ),
        (
            "a",
            svg("", r#"<a transform="scale(2)"><text>ab</text></a>"#),
        ),
        (
            "clip",
            svg(
                "",
                r##"<clipPath id="c" transform="scale(5)"><text transform="scale(7)">ab</text></clipPath><rect width="1000" height="1000" clip-path="url(#c)"/>"##,
            ),
        ),
        (
            "clip bbox",
            svg(
                "",
                r##"<clipPath id="c" clipPathUnits="objectBoundingBox"><text transform="scale(7)">ab</text></clipPath><rect width="1000" height="1000" clip-path="url(#c)"/>"##,
            ),
        ),
        (
            "clip use",
            svg(
                "",
                r##"<defs><text id="t">ab</text></defs><clipPath id="c"><use href="#t" transform="scale(3)"/></clipPath><rect width="1000" height="1000" clip-path="url(#c)"/>"##,
            ),
        ),
        (
            "clip scaled user",
            svg(
                "",
                r##"<clipPath id="c"><text transform="scale(7)">ab</text></clipPath><g transform="scale(0.001)"><rect width="1000" height="1000" clip-path="url(#c)"/></g>"##,
            ),
        ),
        (
            "mask",
            svg(
                "",
                r##"<mask id="m"><text transform="scale(6)">ab</text></mask><rect width="100" height="100" mask="url(#m)"/>"##,
            ),
        ),
        (
            "mask scaled user",
            svg(
                "",
                r##"<mask id="m"><text transform="scale(6)">ab</text></mask><g transform="scale(0.001)"><rect width="100" height="100" mask="url(#m)"/></g>"##,
            ),
        ),
        (
            "mask bbox",
            svg(
                "",
                r##"<mask id="m" maskContentUnits="objectBoundingBox"><text transform="scale(0.01)">ab</text></mask><rect width="100000" height="100000" mask="url(#m)"/>"##,
            ),
        ),
        (
            "pattern",
            svg(
                "",
                r##"<pattern id="p" width="10" height="10" patternUnits="userSpaceOnUse" viewBox="0 0 0.01 0.01"><text>ab</text></pattern><rect width="100" height="100" fill="url(#p)"/>"##,
            ),
        ),
        (
            "pattern bbox",
            svg(
                "",
                r##"<pattern id="p" width="1" height="1" patternContentUnits="objectBoundingBox"><text>ab</text></pattern><rect width="100" height="100" fill="url(#p)"/>"##,
            ),
        ),
        (
            "marker",
            svg(
                "",
                r##"<marker id="k" markerWidth="100" markerHeight="100" viewBox="0 0 0.01 0.01"><text>ab</text></marker><path d="M0 0 L10 10" stroke="black" stroke-width="50" marker-start="url(#k)"/>"##,
            ),
        ),
        (
            "feImage",
            svg(
                "",
                r##"<defs><text id="t" transform="scale(3)">ab</text></defs><filter id="f"><feImage href="#t"/></filter><g transform="scale(2)"><rect width="10" height="10" filter="url(#f)"/></g>"##,
            ),
        ),
        (
            "feImage scaled user",
            svg(
                "",
                r##"<defs><g transform="scale(5)"><text id="t" transform="scale(3)">ab</text></g></defs><filter id="f"><feImage href="#t"/></filter><g transform="scale(0.01)"><rect width="10" height="10" filter="url(#f)"/></g>"##,
            ),
        ),
    ];
    // usvg sizes the content of a marker, a mask fitted to the masked
    // element and a pattern to fit its box, which the survey cannot bound.
    let unbounded = ["mask bbox", "pattern", "pattern bbox", "marker"];
    for (name, text) in cases {
        let usvg = usvg_scales(&text, &fonts);
        assert_eq!(usvg.len(), 1, "{name}: one text laid out");
        match survey_scales(&text, &fonts)
            .into_iter()
            .collect::<Option<Vec<f32>>>()
        {
            None => assert!(unbounded.contains(&name), "{name}: unbounded"),
            // Each copy of the one text is charged, one at a bound at least
            // twice usvg's scale, for rounding.
            Some(bounds) => assert!(
                !unbounded.contains(&name) && bounds.iter().any(|&bound| bound >= 2.0 * usvg[0]),
                "{name}: usvg {usvg:?}, survey {bounds:?}"
            ),
        }
    }
}

#[test]
fn an_inherited_value_is_read_once_however_many_elements_inherit_it() {
    let fonts = alpha();
    // A family list and an id 10,000 characters long, inherited by 2,000
    // spans, each a chunk of its own, in two text elements and by 1,000
    // shapes beside them.
    let family = format!("{}, Alpha", "x".repeat(10_000));
    let id = "i".repeat(10_000);
    let spans = r#"<tspan x="0">a</tspan>"#.repeat(1_000);
    let shapes = r#"<rect width="1" height="1"/>"#.repeat(1_000);
    let text = document(&format!(
        r##"<linearGradient id="{id}"/><g font-family="{family}" fill="url(#{id})"><text>{spans}</text><text>{spans}</text>{shapes}</g>"##
    ));
    let document = parsed(&text);
    let mut survey = surveying_with(&document, &fonts);
    let surveyed = survey.element(document.root_element(), Inherited::default(), 0);
    assert!(surveyed.is_ok(), "{surveyed:?}");
    // What fontdb makes of the list is looked up by its text once.
    assert_eq!(survey.glyphs.queried, 1);
    // Each text is read for its spelling once, and the id for its element.
    assert_eq!(survey.spelled.len(), 2);
    assert_eq!(survey.linked.len(), 1);
}

#[test]
fn text_paths_are_measured_at_the_accuracy_their_scale_asks() {
    let fonts = alpha();
    let at = |path: &str, text: &str| {
        laying_out(
            &format!(
                r##"<path id="p" d="M0 0 C30 40 60 40 90 0" transform="scale({path})"/><g transform="scale({text})"><text><textPath href="#p">ab</textPath></text></g>"##
            ),
            &fonts,
        )
        .unwrap()
    };
    // The curve's control polygon is 130 long, octave 7. At scale 1 the
    // survey allows usvg's accuracy down to a quarter unit and the polygon
    // up to sqrt(2) times as long, so it counts as octave
    // 7 + ceil(log2(4 sqrt(2))) = 10. At 10^6, rounded up to 2^20 and
    // doubled, it counts as 7 + ceil(log2(2^22 sqrt(2))) = 30, and so it
    // does stretched by the path's own transform instead.
    let ((plain, on_plain), (fine, on_fine)) = (measuring(10), measuring(30));
    let finer = (fine - plain) + 2 * (on_fine - on_plain);
    assert_eq!(at("1", "1000000") - at("1", "1"), finer);
    assert_eq!(at("1000000", "1") - at("1", "1"), finer);
}

#[test]
fn glyphs_kurbo_may_never_finish_placing_are_refused() {
    let fonts = alpha();
    let deadline = Err(ProviderError::LimitExceeded(Limit::Deadline));
    let laid = |body: &str| laying_out(body, &fonts).map(drop);
    let along = |d: &str, offset: &str| {
        format!(
            r##"<path id="p" d="{d}"/><text><textPath href="#p" startOffset="{offset}">a</textPath></text>"##
        )
    };
    // Within 2^30 times the accuracy of the text's origin kurbo stops early;
    // the survey counts a quarter unit, so a path reaching 10^6 is measured
    // and one reaching 3 * 10^8 is refused.
    assert_eq!(laid(&along("M0 0 L1000000 0", "0")), Ok(()));
    assert_eq!(laid(&along("M0 0 L300000000 0", "0")), deadline);
    // kurbo never finishes placing a glyph 5 * 10^20 along a segment
    // 1.5 * 10^21 long, and usvg never finishes laying it out.
    assert_eq!(laid(&along("M0 0 L1.5e21 0", "5e20")), deadline);
    // A marker, a mask fitted to the masked element and a pattern scale
    // their content as the survey cannot bound: glyphs along a path there
    // are refused, other text is not, and masks and clip paths in user
    // space keep the bound.
    let path = r#"<path id="p" d="M0 0 L9 0"/>"#;
    let text_path = r##"<text><textPath href="#p">a</textPath></text>"##;
    let unbounded = [
        (
            r#"<marker id="r">"#,
            r##"</marker><path d="M0 0 L10 10" stroke="red" marker-start="url(#r)"/>"##,
        ),
        (
            r#"<pattern id="r" width="10" height="10">"#,
            r##"</pattern><rect width="10" height="10" fill="url(#r)"/>"##,
        ),
        (
            r#"<mask id="r" maskContentUnits="objectBoundingBox">"#,
            r##"</mask><rect width="10" height="10" mask="url(#r)"/>"##,
        ),
    ];
    for (open, close) in unbounded {
        assert_eq!(laid(&format!("{path}{open}{text_path}{close}")), deadline);
        assert_eq!(laid(&format!("{path}{open}<text>a</text>{close}")), Ok(()));
    }
    let bounded = [
        (
            r#"<mask id="r">"#,
            r##"</mask><rect width="10" height="10" mask="url(#r)"/>"##,
        ),
        (
            r#"<clipPath id="r">"#,
            r##"</clipPath><rect width="10" height="10" clip-path="url(#r)"/>"##,
        ),
    ];
    for (open, close) in bounded {
        assert_eq!(laid(&format!("{path}{open}{text_path}{close}")), Ok(()));
    }
}

#[test]
fn a_percentage_offset_measures_the_whole_path_with_or_without_fonts() {
    let spent = |d: &str, offset: &str| {
        let text = document(&format!(
            r##"<path id="p" d="{d}"/><text><textPath href="#p" startOffset="{offset}"/></text>"##
        ));
        let document = parsed(&text);
        let mut survey = surveying(&document);
        survey
            .element(document.root_element(), Inherited::default(), 0)
            .map(|_| survey.nanos)
    };
    let lengthening = |d: &str| spent(d, "50%").map(|nanos| nanos - spent(d, "5").unwrap());
    // usvg measures every segment at half a unit: two 9 long, octave 3,
    // count as octave 3 + ceil(log2(2 sqrt(2))) = 5.
    let node = text::NODES_MARGIN * text::NODE_NANOS;
    assert_eq!(
        lengthening("M0 0 L9 0 L9 9"),
        Ok(2 * u64::from(text::ARCLEN_NODES[5]) * node)
    );
    // Past the reach within which kurbo stops early, rounding may take
    // every segment to its full depth.
    assert_eq!(
        lengthening("M0 0 L1000000000 0"),
        Ok(text::MAX_ARCLEN_NODES * text::NODE_NANOS)
    );
    let far = "L1000000000 0 L0 0 ".repeat(100);
    assert_eq!(
        lengthening(&format!("M0 0 {far}")),
        Err(ProviderError::LimitExceeded(Limit::Deadline))
    );
}

#[test]
fn control_polygons_are_measured_as_kurbo_measures_them() {
    use text::{octave, polygons};
    // Octaves count from 2^-160; zero, subnormal and lengths past those
    // kept fall in the first and last.
    assert_eq!(octave(0.0), 0);
    assert_eq!(octave(f64::from_bits(1)), 0);
    assert_eq!(octave(1.0), 160);
    assert_eq!(octave(1.9), 160);
    assert_eq!(octave(2.0), 161);
    assert_eq!(octave(f64::INFINITY), 299);
    let path = built(|path| {
        path.move_to(1.0, 1.0);
        path.line_to(4.0, 5.0);
        // Raised to a cubic, its inner points a third of the way to the
        // control point: 2, 2 and 2 long.
        path.quad_to(4.0, 8.0, 4.0, 11.0);
        path.cubic_to(4.0, 12.0, 6.0, 12.0, 6.0, 11.0);
        path.close();
    });
    let lengths: Vec<f64> = polygons(&path).collect();
    assert_eq!(lengths.len(), 4);
    assert_eq!(lengths[0], 5.0);
    assert!((lengths[1] - 6.0).abs() < 1e-9, "{}", lengths[1]);
    assert_eq!(lengths[2], 4.0);
    assert!(
        (lengths[3] - 5.0f64.hypot(10.0)).abs() < 1e-9,
        "{}",
        lengths[3]
    );
}

#[test]
fn every_stroke_parses_and_keeps_its_dash_list() {
    let fonts = alpha();
    // What one more element costs, in bytes and nanoseconds, after one.
    let each = |group: &str, element: &str| {
        let cost = |count: usize| {
            let text = document(&format!("<g {group}>{}</g>", element.repeat(count)));
            let document = parsed(&text);
            let mut survey = surveying_with(&document, &fonts);
            let bytes = survey
                .element(document.root_element(), Inherited::default(), 0)
                .unwrap();
            (bytes, survey.nanos)
        };
        let ((one, one_nanos), (two, two_nanos)) = (cost(1), cost(2));
        (two - one, two_nanos - one_nanos)
    };
    let dashed = |group: &str, element: &str| {
        let (bytes, nanos) = each(&format!(r#"{group} stroke-dasharray="1 2 3""#), element);
        let (plain, plain_nanos) = each(group, element);
        (bytes - plain, nanos - plain_nanos)
    };
    let shape = r#"<rect width="1" height="1"/>"#;
    // Three values, an odd list kept twice over, in five bytes.
    let stroke = (3 * DASH_VALUE_BYTES, 5 * DASH_TEXT_NANOS);
    assert_eq!(dashed(r#"stroke="red""#, shape), stroke);
    // A shape that strokes nothing parses no dash list.
    assert_eq!(dashed(r#"stroke="none""#, shape), (0, 0));
    assert_eq!(dashed(r#"stroke="red" stroke-width="0""#, shape), (0, 0));
    // Every span keeps nine copies, and resolves four strokes.
    let (bytes, nanos) = dashed(r#"stroke="red""#, "<text>a</text>");
    assert_eq!(
        (bytes, nanos),
        (SPAN_STROKES * stroke.0, SPAN_RESOLVES * stroke.1)
    );
    // A shorter list declared below a longer one is counted at the longer:
    // three values in five bytes, where it alone counts one in one.
    let own = r#"<rect width="1" height="1" stroke-dasharray="1"/>"#;
    assert_eq!(
        dashed(r#"stroke="red""#, own),
        (stroke.0 - DASH_VALUE_BYTES, stroke.1 - DASH_TEXT_NANOS)
    );
}

#[test]
fn shapes_inheriting_a_long_dash_list_are_refused() {
    // 2,000 paths inherit 100,000 values: usvg held 800 MB of their copies
    // after opening 238 KB, and took 4.1 s parsing them.
    let text = document(&format!(
        r#"<g stroke="red" stroke-dasharray="{}">{}</g>"#,
        "1 ".repeat(100_000),
        r#"<path d="M0 0 L1 1"/>"#.repeat(2_000)
    ));
    assert_eq!(
        price(&parsed(&text), &none(), 64 << 20).map(drop),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
}

/// A document where text with id `evil` lies in `wrapper`, which is
/// `(opening, closing)`, and a `use` copies it.
fn copied_text(wrapper: (&str, &str), text: &str) -> String {
    document(&format!(
        r##"{}{text}{}<use href="#evil"/>"##,
        wrapper.0, wrapper.1
    ))
}

#[test]
fn text_a_use_copies_is_priced_wherever_it_lies() {
    let fonts = alpha();
    let families = (0..100)
        .map(|index| format!("f{index}"))
        .collect::<Vec<_>>()
        .join(",");
    let texts = [
        format!(
            r#"<text id="evil" font-family="{families}">{}</text>"#,
            "<tspan>ab</tspan>".repeat(20)
        ),
        format!(
            r#"<text id="evil" stroke="black" stroke-dasharray="{}">{}</text>"#,
            "1 ".repeat(100),
            "<tspan>ab</tspan>".repeat(20)
        ),
        format!(
            r##"<text id="evil">a{}</text>"##,
            r##"<tref href="#src"/>"##.repeat(20)
        ),
    ];
    let source = format!(r#"<g id="src">{}</g>"#, "<text>abab</text>".repeat(10));
    // What the `use` adds to the price.
    let copy = |wrapper: (&str, &str), text: &str| {
        let with = copied_text(wrapper, text);
        let without = with.replace(r##"<use href="#evil"/>"##, "");
        converting_with(&with, &fonts).unwrap() - converting_with(&without, &fonts).unwrap()
    };
    for text in &texts {
        let text = format!("{source}{text}");
        let kept = copy(("<defs>", "</defs>"), &text);
        // usvg copies the text wherever the XML holds it, so copying it
        // costs at least what copying it out of `defs` does.
        for wrapper in [
            ("<metadata>", "</metadata>"),
            (r##"<use href="#none">"##, "</use>"),
            ("<unknown>", "</unknown>"),
        ] {
            let copied = copy(wrapper, &text);
            assert!(
                copied >= kept,
                "{wrapper:?}: {copied} against {kept}\n{text}"
            );
        }
    }
    // A path along a curve too long to measure is refused, not followed.
    let along = copied_text(
        ("<metadata>", "</metadata>"),
        r##"<text id="evil" font-size="1e20"><textPath href="#p">abab</textPath></text>"##,
    );
    let along = along.replace(
        "<metadata>",
        r#"<defs><path id="p" d="M 0 0 C 1e21 0 1e21 1e21 0 1e21"/></defs><metadata>"#,
    );
    assert!(converting_with(&along, &fonts).is_err());
}

#[test]
fn a_text_path_follows_the_path_usvg_links_not_a_copy_with_its_id() {
    // usvg follows the path in `defs`, too long to measure; the copy of a
    // short one shares its id but not its link.
    let along = document(
        r##"<defs><path id="p" d="M 0 0 L 1.5e21 0"/></defs><metadata><g id="wrap"><path id="p" d="M 0 0 L 1 0"/></g></metadata><use href="#wrap"/><text font-family="Alpha" font-size="10"><textPath href="#p" startOffset="5e20">a</textPath></text>"##,
    );
    assert!(converting_with(&along, &alpha()).is_err());
}

#[test]
fn every_use_searches_all_of_the_xml_within_what_it_names() {
    // What one more `use` of a group holding `inside` takes.
    let each = |inside: &str| {
        let spent = |copies: usize| {
            let text = document(&format!(
                r##"<g id="t">{inside}</g>{}"##,
                r##"<use href="#t"/>"##.repeat(copies)
            ));
            let document = parsed(&text);
            let mut survey = surveying(&document);
            survey
                .element(document.root_element(), Inherited::default(), 0)
                .unwrap();
            survey.nanos
        };
        spent(2) - spent(1)
    };
    let plain = each("<metadata/>");
    // Comments, text and elements usvg drops are visited all the same.
    assert_eq!(
        each("<metadata><!----><x/>text</metadata>") - plain,
        3 * SEARCH_NANOS
    );
    // A `use` in there has its link looked up by two names and resolved,
    // and the walk prices it as parsed where it lies too.
    let resolved = 2 * ATTRIBUTE_NANOS + 5 * HREF_NANOS;
    assert_eq!(
        each(r##"<metadata><use href="#none"/></metadata>"##) - plain,
        SEARCH_NANOS + resolved + ATTRIBUTE_NANOS + resolved
    );
    // So does every `use` within a resource, parsed whether used or not.
    let unused = |inside: &str| {
        let text = document(&format!(
            r##"<pattern id="p"><g id="t">{inside}</g><use href="#t"/></pattern>"##
        ));
        let document = parsed(&text);
        let mut survey = surveying(&document);
        survey
            .element(document.root_element(), Inherited::default(), 0)
            .unwrap();
        survey.nanos
    };
    assert_eq!(
        unused("<!---->".repeat(10).as_str()) - unused(""),
        10 * SEARCH_NANOS
    );
}

#[test]
fn every_parse_reads_each_attribute_and_a_use_looks_its_link_up() {
    // What one more `use` of a group costs, with `attributes` on the `use`.
    let each = |attributes: &str| {
        let spent = |copies: usize| {
            let text = document(&format!(
                r##"<g id="t"/>{}"##,
                format!(r##"<use{attributes} href="#t"/>"##).repeat(copies)
            ));
            let document = parsed(&text);
            let mut survey = surveying(&document);
            survey
                .element(document.root_element(), Inherited::default(), 0)
                .unwrap();
            survey.nanos
        };
        spent(2) - spent(1)
    };
    // Each attribute is read once, and twice more for the link.
    let attributes: String = (0..100).map(|at| format!(r#" a{at}="""#)).collect();
    assert_eq!(each(&attributes) - each(""), 100 * 3 * ATTRIBUTE_NANOS);
}

#[test]
fn what_inherit_resolves_to_in_place_is_found_once_for_each_ancestor() {
    // 100,000 copies of an element linking to one 1,000 groups deep with
    // nothing declared between: a search up the groups for each took
    // seconds, and a frame for each group.
    let deep = format!(
        r#"<defs>{}<g id="x"/>{}</defs>"#,
        "<g>".repeat(1000),
        "</g>".repeat(1000)
    );
    let body = format!(
        r##"{deep}<defs><g id="k">{}</g></defs>{}"##,
        r##"<rect fill="url(#x)"/>"##.repeat(50),
        (0..2000)
            .map(|at| format!(r##"<use id="u{at}" href="#k"/>"##))
            .collect::<String>()
    );
    let text = document(&body);
    let document = parsed(&text);
    // On the stack conversion runs on.
    let took = std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(super::super::STACK_BYTES)
            .spawn_scoped(scope, || {
                let mut survey = surveying(&document);
                let start = std::time::Instant::now();
                survey.fixes(document.root_element(), u64::MAX).unwrap();
                start.elapsed()
            })
            .unwrap()
            .join()
            .unwrap()
    });
    assert!(took.as_secs_f64() < 2.0, "{took:?}");
}

#[test]
fn an_inherit_copies_a_relative_length_to_resolve_again() {
    // usvg copies `200%` into the child as written, and resolves it there
    // against the parent's size, twice the parent's own.
    for (parent, factor) in [
        ("200%", 4.0),
        ("2em", 4.0),
        ("20", 20.0 / DEFAULT_FONT_SIZE),
    ] {
        let text = document(&format!(
            r#"<g font-size="{parent}"><g id="c" font-size="inherit"/></g>"#
        ));
        let document = parsed(&text);
        let mut survey = surveying(&document);
        let child = document
            .descendants()
            .find(|node| node.attribute("id") == Some("c"))
            .unwrap();
        let font = f32::from_bits(survey.context(child).unwrap().font);
        assert_eq!(font, DEFAULT_FONT_SIZE * factor, "{parent}");
    }
    // usvg scales the parent's size by 1.2 for each step a keyword lies
    // from `medium`: `large` under 100 is 120, and its copy 144.
    let text = document(
        r#"<g font-size="100"><g font-size="large"><g id="c" font-size="inherit"/></g></g>"#,
    );
    let document = parsed(&text);
    let mut survey = surveying(&document);
    let child = document
        .descendants()
        .find(|node| node.attribute("id") == Some("c"))
        .unwrap();
    let font = f32::from_bits(survey.context(child).unwrap().font);
    assert!((font - 144.0).abs() < 1e-3, "{font}");
}

#[test]
fn a_clip_path_links_its_own_clip_path_as_usvg_reads_one_link() {
    let clipped = |link: &str| {
        price_of(&format!(
            r##"<defs><clipPath id="c2"><rect/><rect/></clipPath><clipPath id="c1"{link}><rect/></clipPath></defs><rect clip-path="url(#c1)"/>"##
        ))
    };
    let unlinked = clipped("").unwrap();
    let linked = clipped(r##" clip-path="url(#c2)""##).unwrap();
    assert!(linked > unlinked, "{linked} {unlinked}");
    // Spaces within the quotes are read as usvg reads them; a second link
    // makes the value one usvg cannot parse.
    assert_eq!(clipped(r##" clip-path="url(' #c2 ')""##), Ok(linked));
    assert_eq!(clipped(r##" clip-path="url(#c2) url(#c2)""##), Ok(unlinked));
}

#[test]
fn a_list_that_fails_to_parse_keeps_the_filters_it_names() {
    let filters = r#"<defs><filter id="o"><feFlood/></filter><filter id="u" filterUnits="userSpaceOnUse"><feFlood/></filter></defs>"#;
    let base = price_of(filters).unwrap();
    let twice = |list: &str| {
        price_of(&format!(
            r#"{filters}<g filter="{list}"/><g filter="{list}"/>"#
        ))
        .map(|price| price - base)
    };
    let held = twice("url(#o)").unwrap();
    assert_eq!(twice("url(#u)"), Ok(held));
    let groups = twice("none").unwrap();
    // Every filter a list names stays in usvg's cache after the list
    // fails, as in a list that parses, a bounding-box one under an id of
    // its own; a function, and the list's slot for each, are held only
    // while each element converts, never both at once.
    assert_eq!(twice("url(#u) bad()"), Ok(held + LIST_SLOT_BYTES));
    assert_eq!(twice("url(#o) bad()"), Ok(held + LIST_SLOT_BYTES));
    assert_eq!(twice("invert(1) bad()"), Ok(groups + FILTER_FUNCTION_BYTES));
    // Nothing of a list that fails is collected.
    let text = document(&format!(
        r#"{filters}<g filter="url(#u) url(#o) invert(1) bad()"/>"#
    ));
    let document = parsed(&text);
    let mut survey = surveying(&document);
    survey
        .element(document.root_element(), Inherited::default(), 0)
        .unwrap();
    assert_eq!(survey.built, [0; COUNTS]);
}

#[test]
fn every_copy_of_a_marker_shape_painting_with_the_marked_paint_is_collected() {
    // A path with five vertices filled with a gradient, marked by a marker
    // whose shapes paint with that fill: one in the marker, then three
    // through a `use` within it.
    let collected = |content: &str| {
        let text = document(&format!(
            r##"<defs><linearGradient id="g"><stop/></linearGradient><g id="k"><rect fill="context-fill"/><rect fill="context-fill"/><rect fill="context-fill"/></g><marker id="m" overflow="visible">{content}</marker></defs><path fill="url(#g)" marker-mid="url(#m)" d="M0 0 L1 1 L2 0"/>"##
        ));
        let document = parsed(&text);
        let mut survey = surveying(&document);
        survey
            .element(document.root_element(), Inherited::default(), 0)
            .unwrap();
        survey.built[Collected::Linear as usize]
    };
    assert_eq!(collected(r#"<rect fill="context-fill"/>"#), 1 + 5);
    assert_eq!(
        collected(r##"<use href="#k" fill="context-fill"/>"##),
        1 + 5 * 3
    );
}

#[test]
fn a_paint_is_read_as_svgtypes_parses_one() {
    let pattern = r#"<defs><pattern id="p"><rect/><rect/></pattern><rect id="r" fill="context-fill"/></defs>"#;
    for body in [
        r##"<rect fill="url(#p)"/>"##,
        r##"<use href="#r" fill="url(#p)"/>"##,
    ] {
        let plain = price_of(&format!("{pattern}{body}")).unwrap();
        let quoted = price_of(&format!(
            "{pattern}{}",
            body.replace("url(#p)", "url(' #p ')")
        ));
        assert_eq!(quoted, Ok(plain), "{body}");
        let none = price_of(&format!("{pattern}{}", body.replace("url(#p)", "none"))).unwrap();
        assert!(plain > none, "{body}");
    }
}

#[test]
fn what_a_use_converts_for_its_own_paint_is_counted_whole() {
    let surveyed = |body: &str| {
        let text = document(&format!(
            r##"<defs><pattern id="q"><rect filter="invert(1)"/></pattern><pattern id="p"><rect fill="url(#q)"/></pattern><g id="e"/></defs>{body}"##
        ));
        let document = parsed(&text);
        let mut survey = surveying(&document);
        let bytes = survey
            .element(document.root_element(), Inherited::default(), 0)
            .unwrap();
        (bytes, survey.built[Collected::Filter as usize])
    };
    let filters = |body: &str| surveyed(body).1;
    // What it builds is counted once, however it comes to be held.
    assert_eq!(filters(r##"<use href="#e" fill="url(#p)"/>"##), 1);
    assert_eq!(filters(r##"<rect fill="url(#q)"/>"##), 1);
    assert_eq!(
        filters(r##"<use href="#e" fill="url(#p)"/><rect fill="url(#q)"/>"##),
        1
    );
    // usvg may convert it again for each `use`, so each holds it whole.
    let once = surveyed(r##"<use href="#e" fill="url(#p)"/>"##).0;
    let twice = surveyed(r##"<use href="#e" fill="url(#p)"/><use href="#e" fill="url(#p)"/>"##).0;
    let painted = surveyed(r##"<use href="#e" fill="url(#p)"/><use href="#e"/>"##).0;
    let plain = surveyed(r##"<use href="#e"/>"##).0;
    assert!(once > plain);
    assert_eq!(twice - painted, once - plain);
}

#[test]
fn overflow_inherits_from_the_parent_and_is_read_as_written() {
    let text = document(
        r#"<style>.i { overflow: hidden !important }</style><g overflow="visible"><svg id="a" overflow="inherit"/></g><g overflow="hidden"><svg id="b" overflow="inherit"/></g><g><svg id="c" overflow="inherit"/></g><svg id="d" overflow=" visible"/><svg id="e"/><g class="i"><svg id="f" style="overflow: inherit; overflow: visible"/></g>"#,
    );
    let document = parsed(&text);
    let mut survey = surveying(&document);
    let mut overflow = |id: &str| {
        let node = document
            .descendants()
            .find(|node| node.attribute("id") == Some(id))
            .unwrap();
        survey.context(node).unwrap().local[OVERFLOW_SLOT].map(|(value, _)| value.0)
    };
    assert_eq!(overflow("a"), Some("visible"));
    assert_eq!(overflow("b"), Some("hidden"));
    assert_eq!(overflow("c"), Some("visible"));
    assert_eq!(overflow("d"), Some(" visible"));
    assert_eq!(overflow("e"), None);
    // An `!important` value copied stands over a later declaration.
    assert_eq!(overflow("f"), Some("hidden"));
}

#[test]
fn data_urls_and_sliced_aspects_are_read_as_usvg_reads_them() {
    let text = document(
        r#"<image id="a" href=" da&#9;t&#10;a:image/png;base64,AA" preserveAspectRatio="xMidYMid slice"/><image id="b" href="DATA:image/png;base64,AA" preserveAspectRatio="xMidYMid slicer"/><image id="c" href="d ata:image/png;base64,AA" preserveAspectRatio="xMidYMid slice"/>"#,
    );
    let document = parsed(&text);
    let node = |id: &str| {
        document
            .descendants()
            .find(|node| node.attribute("id") == Some(id))
            .unwrap()
    };
    let sliced = |id: &str| clips_viewport(node(id), "image", &Inherited::default(), None);
    assert!(data_url(node("a")).is_some());
    assert!(sliced("a"));
    assert!(data_url(node("b")).is_some());
    assert!(!sliced("b"));
    assert!(data_url(node("c")).is_none());
    assert!(!sliced("c"));
}

#[test]
fn a_use_converts_its_own_mask_and_filter_with_its_own_paints() {
    // The extra a `use` filled with a pattern of two rects takes when its
    // mask, or what its filter's image names, paints with `context-fill`.
    let extra = |own: &str| {
        let priced = |paint: &str| {
            price_of(&format!(
                r##"<defs><pattern id="p"><rect/><rect/></pattern><mask id="m"><rect fill="{paint}"/></mask><rect id="k" fill="{paint}"/><filter id="f"><feImage href="#k"/></filter><g id="e"/></defs><use href="#e" fill="url(#p)" {own}/>"##
            ))
            .unwrap()
        };
        priced("context-fill") - priced("none")
    };
    assert_eq!(extra(r##"mask="url(#m)""##), elements(2));
    assert!(extra(r##"filter="url(#f)""##) >= elements(2));
}

#[test]
fn a_use_size_reaches_every_svg_within() {
    let text = r##"<svg xmlns="http://www.w3.org/2000/svg"><svg id="b" viewBox="0 0 12 12"><svg id="c" viewBox="0 0 12 12"/></svg></svg>"##;
    let document = parsed(text);
    let find = |id: &str| {
        document
            .descendants()
            .find(|node| node.attribute("id") == Some(id))
            .unwrap()
    };
    let sized = Inherited {
        sizing: Sizing {
            given: true,
            size: [24f32.to_bits(); 2],
        },
        ..Inherited::default()
    };
    let outer = placed(sized, find("b"), &attributes(find("b")), 16_384.0);
    assert_eq!(Bound::of(&outer), bound(false, 2.0, 48.0));
    let inner = placed(outer, find("c"), &attributes(find("c")), 16_384.0);
    assert_eq!(Bound::of(&inner), bound(false, 4.0, 48.0 + 2.0 * 48.0));
}

#[test]
fn a_filter_template_builds_anew_for_every_filter_converting_it() {
    let clips = |body: &str| {
        let text = document(&format!(
            r##"<defs><clipPath id="c" clipPathUnits="objectBoundingBox"><rect/></clipPath><filter id="t"><feImage href="#x"/></filter><filter id="a" href="#t"/><filter id="b" href="#t"/><g id="x" clip-path="url(#c)"><rect/></g></defs>{body}"##
        ));
        let document = parsed(&text);
        let mut survey = surveying(&document);
        survey
            .element(document.root_element(), Inherited::default(), 0)
            .unwrap();
        survey.built[Collected::ClipPath as usize]
    };
    let one = clips(r##"<rect filter="url(#a)"/>"##);
    assert_eq!(
        clips(r##"<rect filter="url(#a)"/><rect filter="url(#b)"/>"##),
        one + 1
    );
}

#[test]
fn only_inherit_as_written_takes_the_parent_paint() {
    let painted = |fill: &str| {
        price_of(&format!(
            r##"<defs><pattern id="p"><rect/><rect/></pattern></defs><g fill="url(#p)"><rect fill="{fill}"/></g>"##
        ))
    };
    assert_eq!(painted(" inherit "), painted("none"));
    assert!(painted("inherit").unwrap() > painted("none").unwrap());
}

#[test]
fn a_merge_reads_only_the_children_usvg_keeps() {
    let merged = |children: &str| {
        let text = document(&format!(
            r##"<filter id="f"><feFlood result="r"/><feMerge>{children}</feMerge></filter>"##
        ));
        let document = parsed(&text);
        let filter = document
            .descendants()
            .find(|node| node.has_tag_name("filter"))
            .unwrap();
        surveying(&document).primitive_payloads(filter).unwrap()
    };
    assert_eq!(merged("<style/><style/><style/>"), merged(""));
    assert!(merged("<feMergeNode/>") > merged(""));
}

#[test]
fn the_captured_paint_keeps_the_most_of_each_count_and_its_bytes() {
    let text = document("");
    let document = parsed(&text);
    let mut survey = surveying(&document);
    let mut clipped = [0; COUNTS];
    clipped[Collected::ClipPath as usize] = 5;
    let mut masked = [0; COUNTS];
    masked[Collected::Mask as usize] = 2;
    survey.capture(1000, masked).unwrap();
    survey.capture(10, clipped).unwrap();
    let mut both = masked;
    both[Collected::ClipPath as usize] = 5;
    assert_eq!(survey.captured, (1000, both));
    // Each shape painting with its caller's paint is priced at the most.
    survey.built[DEFERRED] = 3;
    assert_eq!(survey.priced_callers(), 3000);
    assert_eq!(survey.built[Collected::ClipPath as usize], 15);
}

#[test]
fn shapes_painting_with_their_callers_paint_are_priced_whatever_the_order() {
    let priced = |body: &str| {
        price_of(&format!(
            r##"<defs><pattern id="p1">{}</pattern><pattern id="p2"><rect fill="context-fill"/></pattern><mask id="m">{}</mask><g id="g"><rect fill="url(#p2)"/></g></defs>{body}"##,
            "<rect/>".repeat(10),
            r##"<rect fill="url(#p2)"/>"##.repeat(10)
        ))
        .unwrap()
    };
    let masked = r##"<rect mask="url(#m)"/>"##;
    let used = |fill: &str| format!(r##"<use href="#g" fill="{fill}"/>"##);
    let first = priced(&format!("{masked}{}", used("url(#p1)")));
    assert_eq!(first, priced(&format!("{}{masked}", used("url(#p1)"))));
    // Each of the mask's ten shapes and the copy's one takes a copy of
    // `#p1`, whichever converts `#p2` first.
    assert!(first - priced(&format!("{masked}{}", used("none"))) >= 11 * elements(10));
}

#[test]
fn stop_offsets_are_equal_within_four_units_of_the_last_place() {
    let removals = |offsets: &[&str]| {
        let stops: String = offsets
            .iter()
            .map(|offset| format!(r#"<stop offset="{offset}"/>"#))
            .collect();
        let text = document(&format!("<linearGradient>{stops}</linearGradient>"));
        let document = parsed(&text);
        let stops: Vec<Node> = document
            .descendants()
            .filter(|node| node.has_tag_name("stop"))
            .collect();
        stop_removals(&stops)
    };
    // The smallest offset above zero is a unit of the last place from it.
    assert_eq!(removals(&["0", "1e-45"].repeat(32)), 62);
    assert_eq!(removals(&["0.5"; 4]), 2);
    assert_eq!(removals(&["0.1", "0.2", "0.3"]), 0);
    // Three and six units from zero: each next to the one before, so the
    // middle goes, though the first and last are not equal.
    assert_eq!(removals(&["0", "4.2e-45", "8.4e-45"]), 1);
    assert_eq!(removals(&["0", "7e-45", "7e-45"]), 0);
    // Six units from the first, the fourth keeps the third.
    assert_eq!(removals(&["0", "4.2e-45", "8.4e-45", "1.26e-44"]), 1);
}

#[test]
fn a_use_converts_its_own_mask_at_the_size_it_gives() {
    let clipped = |size: &str| {
        price_of(&format!(
            r##"<defs><mask id="m"><svg viewBox="0 0 1 1"/></mask><svg id="s"/></defs><use href="#s" {size} mask="url(#m)"/>"##
        ))
        .unwrap()
    };
    // Sized, the copied `svg` and the one in the mask are each a viewport
    // usvg clips.
    assert_eq!(
        clipped(r#"width="10" height="10""#) - clipped(""),
        2 * CLIP_BYTES
    );
}

#[test]
fn a_use_holds_the_state_it_clones_while_it_resolves_its_paints_and_attachments() {
    let transient = |body: &str| {
        let text = document(&format!(
            r##"<defs><pattern id="p"><rect/></pattern><mask id="m"><rect/></mask><g id="e"/>{body}</defs>"##
        ));
        let document = parsed(&text);
        let mut survey = surveying(&document);
        survey
            .element(document.root_element(), Inherited::default(), 0)
            .unwrap();
        survey.transient
    };
    let dashes = "1 ".repeat(100);
    let list = 100 * DASH_VALUE_BYTES;
    // Within a `use` dashing the copy, another holds the clone of that
    // dash list it makes, and while its fill converts, the pattern's own.
    let within = |own: &str| {
        transient(&format!(
            r##"<g id="i"><use href="#e" {own}/></g><use href="#i" stroke="black" stroke-dasharray="{dashes}"/>"##
        ))
    };
    assert_eq!(within(""), 2 * list);
    assert_eq!(within(r##"fill="url(#p)""##), 3 * list);
    // Its own dash list it holds while its mask converts, as the mask does.
    assert_eq!(
        transient(&format!(
            r##"<use href="#e" stroke="black" stroke-dasharray="{dashes}" mask="url(#m)"/>"##
        )),
        2 * list
    );
}

#[test]
fn a_resource_inherits_where_the_xml_holds_it_within_a_copy() {
    // The pattern's rect inherits its fill from the group around the
    // original, linking back to the pattern, which usvg breaks, not from
    // the `use` copying the group the pattern lies in.
    let svg = r##"<g fill="url(#p)"><g id="g"><pattern id="p"><rect fill="inherit"/></pattern><rect fill="url(#p)"/></g></g><use href="#g" fill="none"/>"##;
    assert!(price_of(svg).is_ok());
}

#[test]
fn a_percentage_width_resolves_against_the_viewport_it_is_used_in() {
    let text = document(r#"<g stroke-width="100%"><svg width="1000000%" height="10"/></g>"#);
    let document = parsed(&text);
    let mut survey = surveying(&document);
    let group = document.root_element().first_element_child().unwrap();
    let svg = group.first_element_child().unwrap();
    let outer = survey.hands(Inherited::default(), group).unwrap();
    assert_eq!(f32::from_bits(outer.width), 16_384.0);
    let handed = survey.hands(outer, svg).unwrap();
    let inner = placed(handed, svg, &attributes(svg), survey.percent_of(&handed));
    // A million times the largest viewport the XML states.
    assert_eq!(f32::from_bits(inner.percent), 163_840_000.0);
    assert_eq!(f32::from_bits(inner.width), 163_840_000.0);
}

#[test]
fn a_current_color_stop_looks_for_its_colour_through_every_ancestor() {
    let nanos = |color: &str| {
        let text = document(&format!(
            r##"<g><linearGradient id="g"><stop stop-color="{color}"/><stop stop-color="{color}"/></linearGradient></g><rect fill="url(#g)"/>"##
        ));
        let document = parsed(&text);
        let mut survey = surveying(&document);
        survey
            .element(document.root_element(), Inherited::default(), 0)
            .unwrap();
        survey.nanos
    };
    // Each of two stops, at the fourth level, the root's the first.
    assert_eq!(
        nanos("currentColor") - nanos("currentcolor"),
        2 * 4 * INHERIT_WALK_NANOS
    );
}

#[test]
fn a_generated_result_name_skips_the_names_given() {
    let payload = |input: &str| {
        let text = document(&format!(
            r#"<filter id="f">{}<feFlood result="result9"/><feFlood/><feOffset in="{input}"/></filter>"#,
            "<feFlood/>".repeat(7)
        ));
        let document = parsed(&text);
        let filter = document
            .descendants()
            .find(|node| node.has_tag_name("filter"))
            .unwrap();
        surveying(&document).primitive_payloads(filter).unwrap()
    };
    // The ninth takes `result10`, `result9` being given, so an input
    // naming it is known, and one naming `result11` takes the last result.
    assert_eq!(payload("result11") - payload("result10"), RESULT_NAME_BYTES);
}

#[test]
fn every_copy_of_a_text_paint_resolves_its_callers_paint() {
    // Without faces, usvg keeps a span's paint in each of its ten chunks,
    // each a copy of `#p2` whose shape takes a copy of `#p1`.
    let priced = |fill: &str| {
        price_of(&format!(
            r##"<defs><pattern id="p1">{}</pattern><pattern id="p2"><rect fill="context-fill"/></pattern><g id="t"><text fill="url(#p2)" x="0 1 2 3 4 5 6 7 8 9">abcdefghij</text></g></defs><use href="#t" fill="{fill}"/>"##,
            "<rect/>".repeat(10)
        ))
        .unwrap()
    };
    assert!(priced("url(#p1)") - priced("none") >= 10 * elements(10));
}

#[test]
fn every_span_holds_the_baseline_shifts_above_it() {
    // usvg lists the baseline shift of each of the 50 elements above a
    // span, a keyword or an absolute length as much as a relative one, in
    // each of the 2,000 spans the copied text makes.
    let priced = |shift: &str| {
        price_of(&format!(
            r##"<defs><text id="s">a</text></defs><text>{}{}{}</text>"##,
            format!("<tspan{shift}>").repeat(50),
            r##"<tref href="#s"/>"##.repeat(2000),
            "</tspan>".repeat(50)
        ))
        .unwrap()
    };
    let plain = priced("");
    for shift in [r#" baseline-shift="2""#, r#" baseline-shift="sub""#] {
        // The list of 50 grows by doubling to room for 64.
        assert!(priced(shift) - plain >= 2000 * 64 * SHIFT_BYTES, "{shift}");
    }
}

#[test]
fn the_survey_counts_its_tables_at_the_room_their_maps_grow_into() {
    // A map holds up to twice its entries' room as it grows.
    let text = document("");
    let document = parsed(&text);
    let mut survey = surveying(&document);
    survey.budget = 1_000;
    assert_eq!(survey.remember(500), Ok(()));
    assert_eq!(survey.remember(1), Err(too_big()));
}
