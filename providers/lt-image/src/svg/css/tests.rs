use simplecss::StyleSheet;

use super::*;

/// The rules simplecss keeps and the declarations they hold.
fn kept_by_simplecss(text: &str) -> (u64, u64) {
    let sheet = StyleSheet::parse(text);
    let declarations = sheet
        .rules
        .iter()
        .map(|rule| rule.declarations.len() as u64)
        .sum();
    (sheet.rules.len() as u64, declarations)
}

fn counted(text: &str) -> Sheet {
    let mut sheet = Sheet::default();
    count(text, &mut sheet).unwrap();
    sheet
}

#[test]
fn a_list_of_selectors_copies_its_declarations_per_selector() {
    let sheet = counted("a,b.c,d e{x:1;y:2}");
    assert_eq!((sheet.rules, sheet.parts), (3, 1 + 2 + 2));
    // Each rule's copy and the list's own.
    assert_eq!(sheet.declarations, (3 + 1) * 2);
    assert_eq!((sheet.kept, sheet.copies), (3, 6));
    let bomb = format!("{}a{{{}}}", "a,".repeat(1000), "x:1;".repeat(1000));
    let sheet = counted(&bomb);
    assert_eq!(sheet.declarations, 1002 * 1000);
    assert!(sheet.bytes() >= 1001 * 1000 * Sheet::DECLARATION_BYTES);
    // At-rules are skipped whole, however large.
    let font = format!(
        "@font-face{{src:url(data:font/woff;base64,{})}}",
        "A".repeat(100_000)
    );
    assert_eq!(counted(&font), Sheet::default());
}

#[test]
fn the_walk_keeps_what_simplecss_keeps() {
    let cases = [
        "",
        "a",
        "{b:c}",
        "a{",
        "a{b:c",
        "@",
        "@x",
        "@import 'x'; a{b:c}",
        "@media x{a{b:c}} d{e:f}",
        "a{b:'}';c:d}",
        "a{b:url(});c:d}",
        "a[x='{'],b{c:d}",
        "a!,b{c:d}",
        "a{!b;c:d} e{f:g}",
        "a{b:c!important;d:e!foo;g:h}",
        "/* c */a/**/b{c:d}",
        "a /* x */ b{c:d}",
        ":hover,a:unknown,b{c:d}",
        ":lang(fr) a{b:c}",
        ":lang() a{b:c}",
        "a > b + c ~ d{e:f}",
        "*{a:b} * *{c:d}",
        "a,{b:c}",
        ",a{b:c}",
        "a{b}",
        "a{:b}",
        "a{b:}",
        "a{b:c;;;d:e}",
        "a{b:c}}d{e:f}",
        "a{{b:c}}e{f:g}",
        "é{a:b}",
        "ü,ö{a:b}",
        "#id.class[attr~=v][a|=w]:first-child{a:b}",
        "a{b:\"x\\\"}\";c:d}",
        "a{*b:c}",
        "a{-b:c}",
        "a{b:#fff;c:#zz}",
        "a{b:1.5em 2% -3px;c:+.5}",
        "a{b:f(x,y) g(z)}",
        "a{b:'unterminated}",
        "a/b{c:d}",
        "a/*x{c:d}",
        "a{b:c/*x*/;d:e}",
        ">a{b:c}",
        "a>{b:c}",
        "a>>b{c:d}",
        "a**{b:c}",
        "[x]{a:b}",
        "[x=]{a:b}",
        "[x~y]{a:b}",
        "a\n,\tb {c : d ; e:f}",
        "@x;@y{}a{b:c}",
        "a{b:c}@x",
        "a b,c{d:e} f,g h{i:j;k:l}",
    ];
    for case in cases {
        let sheet = counted(case);
        assert_eq!(
            (sheet.kept, sheet.copies),
            kept_by_simplecss(case),
            "{case:?}"
        );
    }
}

#[test]
fn generated_sheets_are_counted_as_simplecss_parses_them() {
    const TOKENS: [&str; 34] = [
        "a",
        "b",
        ",",
        "{",
        "}",
        ":",
        ";",
        "!",
        "important",
        " ",
        "/*",
        "*/",
        "'",
        "\"",
        "(",
        ")",
        "[",
        "]",
        "=",
        "~",
        "|",
        ">",
        "+",
        "*",
        ".",
        "#",
        "@m",
        "1",
        "-",
        "%",
        "\\",
        "é",
        "url(",
        "lang",
    ];
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _ in 0..20_000 {
        let length = next() % 40;
        let text: String = (0..length)
            .map(|_| TOKENS[usize::try_from(next() % TOKENS.len() as u64).unwrap()])
            .collect();
        let sheet = counted(&text);
        assert_eq!(
            (sheet.kept, sheet.copies),
            kept_by_simplecss(&text),
            "{text:?}"
        );
        assert!(
            sheet.rules >= sheet.kept && sheet.declarations >= sheet.copies,
            "{text:?}"
        );
    }
}

#[test]
fn deep_selectors_and_comment_runs_are_refused() {
    let compounds = |count: usize| format!("{}{{b:c}}", "a ".repeat(count));
    assert_eq!(
        counted(&compounds(usize::try_from(MAX_NESTING).unwrap())).kept,
        1
    );
    let mut sheet = Sheet::default();
    assert_eq!(
        count(
            &compounds(usize::try_from(MAX_NESTING).unwrap() + 1),
            &mut sheet
        ),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
    // Each comment written straight after another is a level of recursion.
    let comments = |count: usize| format!("a{}b{{c:d}}", "/**/".repeat(count));
    assert!(count(&comments(1000), &mut Sheet::default()).is_ok());
    assert_eq!(
        count(&comments(2000), &mut Sheet::default()),
        Err(ProviderError::LimitExceeded(Limit::Memory))
    );
}
