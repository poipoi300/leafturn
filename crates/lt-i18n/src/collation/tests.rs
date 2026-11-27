//! Locale-aware natural ordering.

use serde_json::Value;

use super::*;

fn sorted(collator: &NaturalCollator, names: &[&str]) -> Vec<String> {
    let mut names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
    names.sort_by(|a, b| collator.compare(a, b));
    names
}

#[test]
fn digit_runs_compare_by_value() {
    let english = NaturalCollator::for_language(Language::English);
    assert_eq!(
        sorted(english, &["page 10", "page 2", "page 1", "Page 3"]),
        ["page 1", "page 2", "Page 3", "page 10"]
    );
    assert_eq!(
        sorted(english, &["img10.jpg", "img9.jpg", "img09.jpg"]),
        ["img09.jpg", "img9.jpg", "img10.jpg"]
    );
}

#[test]
fn only_identical_names_are_equal() {
    let english = NaturalCollator::for_language(Language::English);
    assert_eq!(english.compare("a", "a"), Ordering::Equal);
    // Canonically equivalent, so ICU ties them; code point order decides.
    let composed = "\u{e9}";
    let decomposed = "e\u{301}";
    assert_eq!(
        english.collator.compare(composed, decomposed),
        Ordering::Equal
    );
    assert_eq!(english.compare(composed, decomposed), Ordering::Greater);
    assert_eq!(english.compare(decomposed, composed), Ordering::Less);
    assert_eq!(english.compare("01", "1"), Ordering::Less);
}

#[test]
fn letters_follow_the_locale() {
    let names = ["oso", "ñu", "nube"];
    assert_eq!(
        sorted(NaturalCollator::for_language(Language::Spanish), &names),
        ["nube", "ñu", "oso"]
    );
    assert_eq!(
        sorted(NaturalCollator::for_language(Language::English), &names),
        ["ñu", "nube", "oso"]
    );
    assert_eq!(
        sorted(
            NaturalCollator::for_language(Language::Japanese),
            &["さくら", "カメラ", "あめ"]
        ),
        ["あめ", "カメラ", "さくら"]
    );
    // Pinyin puts ā before zhōng; stroke order puts the four-stroke 中 first.
    assert_eq!(
        sorted(
            NaturalCollator::for_language(Language::SimplifiedChinese),
            &["中", "阿"]
        ),
        ["阿", "中"]
    );
    assert_eq!(
        sorted(
            NaturalCollator::for_language(Language::TraditionalChinese),
            &["阿", "中"]
        ),
        ["中", "阿"]
    );
    assert_eq!(
        sorted(
            NaturalCollator::for_language(Language::Russian),
            &["яблоко", "банан", "арбуз"]
        ),
        ["арбуз", "банан", "яблоко"]
    );
    assert_eq!(
        sorted(
            NaturalCollator::for_language(Language::Korean),
            &["하나", "가방", "나무"]
        ),
        ["가방", "나무", "하나"]
    );
}

#[test]
fn any_locale_can_be_asked_for() {
    let names = ["zebra", "äpple", "ål"];
    assert_eq!(
        sorted(&NaturalCollator::new("sv_SE.UTF-8"), &names),
        ["zebra", "ål", "äpple"]
    );
    assert_eq!(
        sorted(&NaturalCollator::new("de"), &names),
        ["ål", "äpple", "zebra"]
    );
    // A tag that does not parse is the root collation.
    assert_eq!(
        sorted(&NaturalCollator::new("not a locale"), &names),
        ["ål", "äpple", "zebra"]
    );
    assert!(format!("{:?}", NaturalCollator::new("en")).starts_with("NaturalCollator"));
}

#[test]
fn entry_paths_sort_directories_first() {
    let collator = NaturalCollator::for_language(Language::English);
    let mut names = vec![
        "sub/2.jpg",
        "b.jpg",
        "sub/10.jpg",
        "a/z.jpg",
        "a/b/1.jpg",
        "A.jpg",
    ];
    names.sort_by(|a, b| collator.compare_entry_paths(a, b));
    assert_eq!(
        names,
        [
            "A.jpg",
            "b.jpg",
            "a/z.jpg",
            "a/b/1.jpg",
            "sub/2.jpg",
            "sub/10.jpg"
        ]
    );
    assert_eq!(collator.compare_entry_paths("a/b", "a\\b"), Ordering::Equal);
    assert_eq!(collator.compare_entry_paths("a", "a/"), Ordering::Equal);
    assert!(std::ptr::eq(
        collator,
        NaturalCollator::for_language(Language::English)
    ));
}

/// The upstream corpus groups whose order follows from digit values, prefixes
/// and directory structure alone, which any natural ordering must agree on.
const LOCALE_INDEPENDENT_GROUPS: [&str; 6] = [
    "digits",
    "zero-padded",
    "dotted-versions",
    "long-digit-runs",
    "paths",
    "mixed-separators",
];

/// Cases decided by upstream's tokenizer rather than by digit values: a dot
/// joins the number before it only when a digit follows, so NeeView puts
/// `1.a` before `1.5`, where ICU compares the letter with the digit.
const TOKENIZER_CASES: [&str; 1] = ["dotted-trailing-and-broken"];

#[test]
fn the_upstream_corpus_agrees_where_order_does_not_depend_on_culture() {
    let corpus: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/natural-sort/corpus.json"
    ))
    .expect("the corpus is JSON");
    let collator = NaturalCollator::for_language(Language::English);
    let mut checked = 0;
    for case in corpus["cases"].as_array().expect("cases") {
        let group = case["group"].as_str().expect("group");
        let id = case["id"].as_str().expect("id");
        if case["comparator"] != "natural"
            || !LOCALE_INDEPENDENT_GROUPS.contains(&group)
            || TOKENIZER_CASES.contains(&id)
        {
            continue;
        }
        let names: Vec<&str> = case["names"]
            .as_array()
            .expect("names")
            .iter()
            .map(|name| name.as_str().expect("a name"))
            .collect();
        let entry_path = case["subject"] == "entry-path";
        let compare = |a: &str, b: &str| {
            if entry_path {
                collator.compare_entry_paths(a, b)
            } else {
                collator.compare(a, b)
            }
        };
        // Each position holds an index or a nested array of equal indices.
        let ranks: Vec<Vec<usize>> = case["order"]
            .as_array()
            .expect("order")
            .iter()
            .map(|rank| match rank {
                Value::Array(equal) => equal
                    .iter()
                    .map(|index| usize::try_from(index.as_u64().expect("index")).expect("small"))
                    .collect(),
                index => vec![usize::try_from(index.as_u64().expect("index")).expect("small")],
            })
            .collect();
        for (position, rank) in ranks.iter().enumerate() {
            for later in ranks.iter().skip(position + 1).flatten() {
                for earlier in rank {
                    assert_eq!(
                        compare(names[*earlier], names[*later]),
                        Ordering::Less,
                        "{}: {} before {}",
                        case["id"],
                        names[*earlier],
                        names[*later]
                    );
                }
            }
            if entry_path {
                for pair in rank.windows(2) {
                    assert_eq!(compare(names[pair[0]], names[pair[1]]), Ordering::Equal);
                }
            }
        }
        checked += 1;
    }
    assert!(checked >= 20, "only {checked} corpus cases checked");
    assert_eq!(collator.compare("1.5", "1.a"), Ordering::Less);
}
