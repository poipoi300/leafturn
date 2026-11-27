use resvg::usvg::roxmltree::ParsingOptions;

use super::*;

const HEAD: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" xmlns:x="urn:x" xmlns:s="http://www.w3.org/2000/svg">"#;

fn parsed(text: &str) -> Document<'_> {
    let options = ParsingOptions {
        allow_dtd: true,
        ..ParsingOptions::default()
    };
    Document::parse_with_options(text, options).unwrap()
}

/// The element of `document` marked `n="name"`.
fn named<'a, 'input>(document: &'a Document<'input>, name: &str) -> Node<'a, 'input> {
    document
        .descendants()
        .find(|node| node.attribute("n") == Some(name))
        .unwrap()
}

#[test]
fn attributes_and_links_are_read_as_usvg_copies_them() {
    let text = format!(
        r##"{HEAD}<rect n="r" x:width="9" s:width="1" width="2" xml:height="3" height="4"/>
        <use n="u" xlink:href="#a" href="#b"/><pattern n="p" href=" #c" xlink:href="#d"/>
        <use n="v" href="#e f"/><use n="w"/></svg>"##
    );
    let document = parsed(&text);
    let rect = named(&document, "r");
    // The first of a name in no namespace or the SVG, XLink or XML one.
    assert_eq!(attribute(rect, "width"), Some("1"));
    assert_eq!(attribute(rect, "height"), Some("3"));
    assert_eq!(attribute(rect, "fill"), None);
    assert!(copied(None) && copied(Some(XML_NS)) && !copied(Some("urn:x")));
    // A `use` reads `xlink:href` first from the XML; other links the first
    // `href` usvg copies, read as an IRI.
    assert_eq!(xml_href(named(&document, "u")), Some("a"));
    assert_eq!(href(named(&document, "u")), Some("a"));
    assert_eq!(href(named(&document, "p")), Some("c"));
    assert_eq!(xml_href(named(&document, "p")), Some("d"));
    assert_eq!(xml_href(named(&document, "v")), None);
    assert_eq!(xml_href(named(&document, "w")), None);
}

#[test]
fn usvg_knows_svg_elements_in_no_namespace_or_the_svg_one() {
    let text = format!(r#"{HEAD}<rect n="r"/><x:rect n="x"/><foo n="f"/>t</svg>"#);
    let document = parsed(&text);
    assert_eq!(known(named(&document, "r")), Some("rect"));
    assert_eq!(known(named(&document, "x")), None);
    assert_eq!(known(named(&document, "f")), None);
    assert_eq!(known(document.root_element().last_child().unwrap()), None);
    let bare = parsed(r#"<svg><rect n="r"/></svg>"#);
    assert_eq!(known(named(&bare, "r")), Some("rect"));
}

#[test]
fn the_tree_keeps_what_usvg_parses() {
    let text = format!(
        r##"{HEAD}<g n="g"><x:g n="foreign"><rect n="hidden"/></x:g>
        <foo n="unknown"><rect n="unknown child"/></foo><style n="style"/></g>
        <use n="use" href="#g"><rect n="use child"/></use>
        <text n="text">a<tspan n="tspan">b<rect n="shape in text"/>
        <tref n="tref" href="#g"><tspan n="tref child"/></tref></tspan>
        <textPath n="path"/><a n="a"/></text>
        <text n="other"><tspan n="outer"><textPath n="deep path"/></tspan></text>
        <tref n="loose tref"><rect n="loose tref child"/></tref></svg>"##
    );
    let document = parsed(&text);
    let tree = Tree::of(&document);
    for name in [
        "g",
        "use",
        "text",
        "tspan",
        "tref",
        "path",
        "a",
        "other",
        "outer",
        "loose tref",
        "loose tref child",
    ] {
        assert!(tree.kept.contains(&named(&document, name).id()), "{name}");
    }
    for name in [
        "foreign",
        "hidden",
        "unknown",
        "unknown child",
        "style",
        "use child",
        "shape in text",
        "tref child",
        "deep path",
    ] {
        assert!(!tree.kept.contains(&named(&document, name).id()), "{name}");
    }
    // Only a `tref` within text copies text.
    assert_eq!(tree.trefs, HashSet::from([named(&document, "tref").id()]));
}

#[test]
fn links_take_the_last_kept_element_and_a_use_the_first_of_the_xml() {
    let text = format!(
        r#"{HEAD}<x:g id="p" n="decoy"/><pattern id="p" n="first"/><pattern xml:id="p" n="second"/><foo><pattern id="p" n="dropped"/></foo></svg>"#
    );
    let document = parsed(&text);
    let tree = Tree::of(&document);
    assert_eq!(tree.links["p"], named(&document, "second"));
    // The root, the `svg` element and the decoy are searched.
    assert_eq!(tree.ids["p"], (named(&document, "decoy"), 3));
    assert_eq!(tree.nodes, 7);
}

/// Whether the templates of a document holding `body` end.
fn ends(body: &str) -> Result<(), ProviderError> {
    let text = format!("{HEAD}{body}</svg>");
    let document = parsed(&text);
    Tree::of(&document).templates_end()
}

#[test]
fn template_chains_that_loop_are_refused() {
    // Chains that end, at a missing link, a self link, another kind or an
    // element usvg drops.
    for body in [
        r##"<linearGradient id="a" href="#b"/><radialGradient id="b" href="#c"/><linearGradient id="c" href="#none"/>"##,
        r##"<pattern id="a" href="#b"/><pattern id="b" href="#b"/>"##,
        r##"<filter id="a" href="#b"/><pattern id="b" href="#a"/><rect id="c" href="#c"/>"##,
        r##"<pattern id="a" href="#b"/><x:pattern id="b" href="#a"/>"##,
        r##"<pattern id="a" href="#b"/><pattern id="b" href="#c"/><pattern id="c" href="#d"/><pattern id="d"/>"##,
    ] {
        assert_eq!(ends(body), Ok(()), "{body}");
    }
    // Loops of any length, whatever leads into them; usvg follows those
    // that do not pass through where it started forever.
    for body in [
        r##"<pattern id="p1" href="#p2"/><pattern id="p2" href="#p3"/><pattern id="p3" href="#p2"/>"##,
        r##"<filter id="f1" href="#f2"/><filter id="f2" href="#f3"/><filter id="f3" href="#f2"/>"##,
        r##"<linearGradient id="g1" href="#g2"/><radialGradient id="g2" href="#g3"/><linearGradient id="g3" href="#g2"/>"##,
        r##"<pattern id="a" href="#b"/><pattern id="b" href="#a"/>"##,
        r##"<pattern id="a" xlink:href="#b" href="#none"/><pattern id="b" href="#a"/>"##,
    ] {
        assert_eq!(ends(body), Err(cycle()), "{body}");
    }
}
