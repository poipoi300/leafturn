use lt_format_api::{Limit, ProviderError};

use super::{ATTRIBUTE_PAIR_NANOS, ENTITY_NANOS, NAMESPACE_BYTES, NAMESPACE_NANOS, preflight};
use crate::svg::survey::MAX_NANOS;

const DEADLINE: ProviderError = ProviderError::LimitExceeded(Limit::Deadline);

/// An element with `count` attributes.
fn attributes(count: usize) -> String {
    (0..count).map(|at| format!(r#" a{at}="""#)).collect()
}

/// The most attributes one element may have.
fn most() -> usize {
    let pairs = MAX_NANOS / ATTRIBUTE_PAIR_NANOS;
    // The largest n with n (n - 1) / 2 <= pairs.
    let mut count = 1u64;
    while count * (count + 1) / 2 <= pairs {
        count += 1;
    }
    usize::try_from(count).unwrap()
}

#[test]
fn attribute_pairs_are_counted_on_each_element() {
    let at_most = most();
    assert_eq!(
        preflight(format!("<g{}/>", attributes(at_most)).as_bytes()),
        Ok(0)
    );
    assert_eq!(
        preflight(format!("<g{}/>", attributes(at_most + 1)).as_bytes()),
        Err(DEADLINE)
    );
    // Split over two elements, they pass.
    let half = attributes(at_most / 2 + 1);
    assert!(preflight(format!("<g{half}><g{half}/></g>").as_bytes()).is_ok());
    // `=` in values, comments, character data and instructions is no
    // attribute.
    let quoted = "a=".repeat(at_most + 1);
    for text in [
        format!(r#"<g data="{quoted}" more='{quoted}'/>"#),
        format!("<!--{quoted}--><g/>"),
        format!("<g><![CDATA[{quoted}]]></g>"),
        format!("<?pi {quoted}?><g/>"),
        format!("<g>{quoted}</g>"),
    ] {
        assert_eq!(preflight(text.as_bytes()), Ok(0), "{text:.20}");
    }
}

#[test]
fn a_doctype_is_read_as_roxmltree_reads_it() {
    let many = format!("<g{}/>", attributes(most() + 1));
    // A quote within a comment, an instruction or another declaration of
    // the subset opens no literal.
    for subset in [
        "<!-- ' -->",
        "<?pi ' ?>",
        r#"<!ELEMENT g ANY><!ATTLIST g a CDATA "'">"#,
        r#"<!ENTITY % p "'"><!ENTITY e SYSTEM "x'">"#,
    ] {
        let text = format!("<!DOCTYPE svg [ {subset} ]>{many}");
        assert_eq!(preflight(text.as_bytes()), Err(DEADLINE), "{subset}");
    }
    let plain = format!(r#"<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "x">{many}"#);
    assert_eq!(preflight(plain.as_bytes()), Err(DEADLINE));
    // An entity's markup is parsed at every reference to it, and at every
    // reference within another entity.
    let half = attributes(most() / 2 + 1).replace('"', "'");
    let once = format!(r#"<!DOCTYPE svg [<!ENTITY e "<g{half}/>">]><svg>&e;</svg>"#);
    assert!(preflight(once.as_bytes()).is_ok());
    let thrice = once.replace("&e;", "&e;&e;&e;&e;");
    assert_eq!(preflight(thrice.as_bytes()), Err(DEADLINE));
    let nested = format!(
        r#"<!DOCTYPE svg [<!ENTITY e "<g{half}/>"><!ENTITY f "&e;&e;"><!ENTITY h '&f;&f;'>]><svg>&h;</svg>"#
    );
    assert_eq!(preflight(nested.as_bytes()), Err(DEADLINE));
    // References roxmltree resolves to no markup cost nothing: characters,
    // predefined and unknown names, and a loop.
    let loops =
        r#"<!DOCTYPE svg [<!ENTITY a "&b;"><!ENTITY b "&a;">]><svg>&#38;&amp;&none;&a; &x</svg>"#;
    assert_eq!(preflight(loops.as_bytes()), Ok(0));
    // roxmltree keeps parameter entities with the general ones, so that a
    // general reference to one parses its markup, unless a declaration of
    // the name came before it.
    let parameter = thrice.replace("<!ENTITY e", "<!ENTITY % e");
    assert_eq!(preflight(parameter.as_bytes()), Err(DEADLINE));
    let shadowed = thrice.replace("<!ENTITY e", "<!ENTITY % e 'x'><!ENTITY e");
    assert!(preflight(shadowed.as_bytes()).is_ok());
    // Any other declaration ends at its first `>`, a quote and all, and the
    // markup after it is the document's.
    let attlist = format!("<!DOCTYPE svg [<!ATTLIST svg x '> ]>{many}");
    assert_eq!(preflight(attlist.as_bytes()), Err(DEADLINE));
    // A DOCTYPE within an entity is skipped, and one cut short ends it all.
    assert_eq!(
        preflight(b"<!DOCTYPE svg [<!ENTITY e '<!DOCTYPE x>'>]><svg>&e;</svg>"),
        Ok(0)
    );
    assert_eq!(preflight(b"<!DOCTYPE svg [<!ENTITY e"), Ok(0));
    assert_eq!(preflight(b"<!DOCTYPE svg [ x ]><g/>"), Ok(0));
}

#[test]
fn every_lookup_passes_every_namespace_in_scope() {
    let declare = |count: usize| -> String {
        (0..count)
            .map(|at| format!(r#" xmlns:n{at}="u""#))
            .collect()
    };
    // Each element under 100 namespaces, besides `xml`, passes all of them
    // for its own prefix and each of its prefixed attributes'.
    let cost = |inside: &str| {
        let text = format!("<g{}>{inside}</g>", declare(100));
        preflight(text.as_bytes()).unwrap()
    };
    // The root's own list copies `xml`.
    assert_eq!(cost(""), NAMESPACE_BYTES);
    // A child declaring one more copies all 101.
    assert_eq!(
        cost(r#"<x xmlns:m="v"/>"#),
        NAMESPACE_BYTES + 101 * NAMESPACE_BYTES
    );
    // Lookups pass the limit only once they add up: under 10,000
    // namespaces, each element looks two prefixes up past 10,001.
    let per_element = 2 * 10_001 * NAMESPACE_NANOS;
    // Besides the root's declarations, compared in pairs.
    let root = 10_000 * 9_999 / 2 * ATTRIBUTE_PAIR_NANOS + 2 * 10_001 * NAMESPACE_NANOS;
    let elements = usize::try_from((MAX_NANOS - root) / per_element).unwrap();
    let under = |count: usize| {
        format!(
            "<g{}>{}</g>",
            declare(10_000),
            r#"<n0:x n1:a=""/>"#.repeat(count)
        )
    };
    assert!(preflight(under(elements - 100).as_bytes()).is_ok());
    assert_eq!(preflight(under(elements + 100).as_bytes()), Err(DEADLINE));
    // An entity's lookups pass the namespaces in scope where it is named.
    let entity = format!(
        r#"<!DOCTYPE svg [<!ENTITY e "{}">]><g{}>{}</g>"#,
        "<n0:x n1:a=''/>".repeat(100),
        declare(10_000),
        "&e;".repeat(elements / 100 + 10),
    );
    assert_eq!(preflight(entity.as_bytes()), Err(DEADLINE));
    // A tag cut short, an attribute without a value, and a stray close.
    assert!(preflight(b"</g><g a b='1' c=d e").is_ok());
}

fn corrupt(text: &str) -> bool {
    matches!(preflight(text.as_bytes()), Err(ProviderError::Corrupt(_)))
}

#[test]
fn an_entity_closes_what_it_opens() {
    // 2 x 500 namespaces an entity left in scope, over 15,000 elements that
    // each copy them: roxmltree spent minutes copying.
    let declare: String = (0..500)
        .map(|at| format!(" xmlns:z{at}='http://z'"))
        .collect();
    let leaked = |entity: &str| {
        format!(
            r#"<!DOCTYPE svg [<!ENTITY e "{entity}">]><svg>&e;&e;{}</svg>"#,
            r#"<g xmlns:z="http://z"/>"#.repeat(15_000)
        )
    };
    assert!(corrupt(&leaked(&format!("<g{declare}>"))));
    assert!(corrupt(&leaked(&format!("<g{declare}></g></g>"))));
    // Closed, they leave nothing in scope.
    assert!(preflight(leaked(&format!("<g{declare}/><g></g>")).as_bytes()).is_ok());
}

#[test]
fn references_nest_as_deep_as_roxmltree_resolves_them() {
    let chain = |count: usize| {
        let declared: String = (0..count)
            .map(|at| format!("<!ENTITY e{at} '&e{};'>", at + 1))
            .collect();
        format!("<!DOCTYPE svg [{declared}<!ENTITY e{count} 'x'>]><svg>&e0;</svg>")
    };
    // Ten references deep resolve; an eleventh is refused, and so is a
    // chain of thousands, without a frame for each.
    assert_eq!(preflight(chain(9).as_bytes()), Ok(0));
    assert!(corrupt(&chain(10)));
    assert!(corrupt(&chain(100_000)));
    // An entity's text read once nests as deep wherever it is named: m0
    // reaches five deep, and named six deep it passes ten.
    let warmed = |first: &str| {
        let mut declared: String = (0..5)
            .map(|at| format!("<!ENTITY m{at} '&m{};'>", at + 1))
            .collect();
        declared += "<!ENTITY m5 'x'>";
        declared += &(0..5)
            .map(|at| format!("<!ENTITY e{at} '&e{};'>", at + 1))
            .collect::<String>();
        declared += "<!ENTITY e5 '&m0;'>";
        format!("<!DOCTYPE svg [{declared}]><svg>{first}&e0;</svg>")
    };
    assert!(corrupt(&warmed("")));
    assert!(corrupt(&warmed("&m0;")));
    assert_eq!(
        preflight(warmed("&m0;").replace("&e0;", "").as_bytes()),
        Ok(0)
    );
}

#[test]
fn copying_namespaces_into_each_list_is_quadratic_in_scope() {
    let declare = |count: usize| -> String {
        (0..count)
            .map(|at| format!(r#" xmlns:n{at}="u""#))
            .collect()
    };
    // Under 10,000 namespaces, each element declaring one more searches
    // its own list for each of the 10,001 it copies.
    let copies = |count: usize| {
        format!(
            "<g{}>{}</g>",
            declare(10_000),
            r#"<x xmlns:m="v"/>"#.repeat(count)
        )
    };
    let root = 10_000 * 9_999 / 2 * ATTRIBUTE_PAIR_NANOS + (10_001 + 10_001 + 1) * NAMESPACE_NANOS;
    let each = (10_002 + 2 * 10_001 + 10_001 * 10_001) * NAMESPACE_NANOS;
    let elements = usize::try_from((MAX_NANOS - root) / each).unwrap();
    assert!(preflight(copies(elements).as_bytes()).is_ok());
    assert_eq!(preflight(copies(elements + 1).as_bytes()), Err(DEADLINE));
    // Within an entity, the namespaces in scope where it is named count.
    let named = format!(
        r#"<!DOCTYPE svg [<!ENTITY e '<x xmlns:m="v"/>'>]><g{}>{}</g>"#,
        declare(10_000),
        "&e;".repeat(elements + 1)
    );
    assert_eq!(preflight(named.as_bytes()), Err(DEADLINE));
}

#[test]
fn every_reference_passes_the_entities_declared() {
    let declared: String = (0..10_000)
        .map(|at| format!("<!ENTITY e{at} 'x'>"))
        .collect();
    let limit = usize::try_from(MAX_NANOS / (10_000 * ENTITY_NANOS)).unwrap();
    let text = |count: usize| {
        format!(
            "<!DOCTYPE svg [{declared}]><svg>{}</svg>",
            "&e9999;".repeat(count)
        )
    };
    assert!(preflight(text(limit - 100).as_bytes()).is_ok());
    assert_eq!(preflight(text(limit + 100).as_bytes()), Err(DEADLINE));
    // A reference in an attribute's value is looked up all the same.
    let valued = format!(
        "<!DOCTYPE svg [{declared}]><svg a='{}'/>",
        "&e9999;".repeat(limit + 100)
    );
    assert_eq!(preflight(valued.as_bytes()), Err(DEADLINE));
}
