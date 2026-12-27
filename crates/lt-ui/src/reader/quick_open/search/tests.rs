use std::time::{Duration, Instant};

use super::*;

/// PLAN §8.4: quick-open answers a keystroke in under 30 ms. `.config/nextest.toml`
/// runs the latency tests alone so parallel tests do not skew them.
pub(in crate::reader) const QUERY_BUDGET: Duration = Duration::from_millis(30);

fn entry(category: Category, label: &str, detail: &str) -> Entry {
    Entry {
        category,
        label: label.into(),
        detail: detail.into(),
        number: None,
    }
}

fn page(number: usize, label: &str) -> Entry {
    Entry {
        number: Some(number),
        ..entry(Category::Page, label, &format!("Page {number}"))
    }
}

fn labels(corpus: &Corpus, query: &str) -> Vec<String> {
    corpus
        .search(&Query::parse(query))
        .iter()
        .map(|hit| corpus.entries()[hit.index].label.clone())
        .collect()
}

/// A library's worth of entries: thousands of recent books and bookmarks,
/// playlists and the pages of a long book, named as scans and archives are.
pub(in crate::reader) fn library(books: usize, pages: usize) -> Vec<Entry> {
    const SERIES: [&str; 8] = [
        "Yotsuba&!",
        "Vinland Saga",
        "Berserk",
        "The Ancient Magus' Bride",
        "Dungeon Meshi",
        "Frieren - Beyond Journey's End",
        "Mushishi",
        "Witch Hat Atelier",
    ];
    let mut entries = Vec::with_capacity(books * 2 + pages);
    for number in 0..books {
        let series = SERIES[number % SERIES.len()];
        let volume = number / SERIES.len() + 1;
        entries.push(entry(
            Category::History,
            &format!("{series} v{volume:02} (2019) [Digital] [Group-{number}].cbz"),
            &format!("/library/comics/{series}/{series} v{volume:02}.cbz"),
        ));
    }
    for number in 0..books / 2 {
        let series = SERIES[(number * 3) % SERIES.len()];
        entries.push(entry(
            Category::Bookmark,
            &format!("{series} - Chapter {number:03}.zip"),
            &format!("D:\\Reading\\{series}\\Chapter {number:03}.zip"),
        ));
        entries.push(entry(
            Category::Playlist,
            &format!("Favourite spreads {number}"),
            &format!("Playlist {}", number % 40),
        ));
    }
    entries.extend((1..=pages).map(|number| page(number, &format!("img_{number:05}.jpg"))));
    entries
}

#[test]
fn exact_names_beat_prefixes_runs_and_scattered_letters() {
    let corpus = Corpus::new(vec![
        entry(Category::History, "Vinland", ""),
        entry(Category::History, "Saga of Vinland", ""),
        entry(Category::History, "vinland saga", ""),
        entry(Category::Bookmark, "Invinlandish", ""),
        entry(Category::Bookmark, "Vivid Inland", ""),
        entry(Category::Playlist, "Nothing", ""),
    ]);
    assert_eq!(
        labels(&corpus, "vinland"),
        [
            "Vinland",
            "vinland saga",
            "Saga of Vinland",
            "Invinlandish",
            "Vivid Inland"
        ]
    );
    // Case, spaces and punctuation do not matter.
    assert_eq!(labels(&corpus, "VIN-LAND")[0], "Vinland");
    assert_eq!(labels(&corpus, "zzz"), Vec::<String>::new());
    // A query without words lists everything in corpus order.
    assert_eq!(labels(&corpus, "  ").len(), 6);
    assert!(Query::parse("  ").is_empty());
}

#[test]
fn every_word_must_match_and_the_better_reading_wins() {
    let corpus = Corpus::new(vec![
        entry(Category::History, "Witch Hat Atelier v03", ""),
        entry(Category::History, "Hat Witch", ""),
        entry(Category::History, "Atelier", ""),
    ]);
    assert_eq!(labels(&corpus, "witch atelier"), ["Witch Hat Atelier v03"]);
    assert_eq!(
        labels(&corpus, "hat witch"),
        ["Hat Witch", "Witch Hat Atelier v03"]
    );
}

#[test]
fn ties_keep_the_corpus_order() {
    let corpus = Corpus::new(vec![
        entry(Category::History, "Book B", ""),
        entry(Category::History, "Book A", ""),
        entry(Category::Page, "Book C", ""),
    ]);
    assert_eq!(labels(&corpus, "book"), ["Book B", "Book A", "Book C"]);
    for _ in 0..3 {
        assert_eq!(labels(&corpus, "book"), ["Book B", "Book A", "Book C"]);
    }
}

#[test]
fn highlights_are_the_label_characters_that_matched() {
    let corpus = Corpus::new(vec![
        entry(Category::History, "Dungeon Meshi v01.cbz", ""),
        entry(Category::Bookmark, "İstanbul", ""),
        entry(Category::Page, "img_00042.jpg", "Page 42"),
    ]);
    let lit = |query: &str| {
        let query = Query::parse(query);
        let best = corpus.search(&query)[0];
        (best.index, corpus.highlights(&query, best.index))
    };
    // A prefix lights up its run, scattered letters each letter.
    assert_eq!(lit("dun").1, [0, 1, 2]);
    assert_eq!(lit("meshi").1, [8, 9, 10, 11, 12]);
    assert_eq!(lit("dms").1, [0, 8, 10]);
    assert_eq!(lit("dungeon meshi").1.len(), 12);
    // A capital that lower-cases to two letters lights up once.
    assert_eq!(lit("istan").1, [0, 1, 2, 3, 4]);
    // A match in the detail line lights up nothing in the label.
    let (detail, letters) = lit("page");
    assert_eq!(corpus.entries()[detail].label, "img_00042.jpg");
    assert!(letters.is_empty());
    // Not even when the label matches too, but worse.
    let spread = Corpus::new(vec![entry(Category::History, "a x b", "ab")]);
    assert!(spread.highlights(&Query::parse("ab"), 0).is_empty());
    // Nor does an entry the query does not find.
    assert!(corpus.highlights(&Query::parse("page"), 0).is_empty());
}

#[test]
fn a_run_that_starts_a_word_beats_an_earlier_one_inside_a_word() {
    for (name, query, letters) in [
        ("Cab ab", "ab", [4, 5]),
        // The runs overlap.
        ("Ba aa", "aa", [3, 4]),
        ("Éé éa", "éa", [3, 4]),
        // No run starts a word, so the first one counts.
        ("Cabab", "ab", [1, 2]),
    ] {
        let corpus = Corpus::new(vec![entry(Category::History, name, "")]);
        assert_eq!(
            corpus.highlights(&Query::parse(query), 0),
            letters,
            "{name}"
        );
    }
}

#[test]
fn the_detail_line_matches_for_less_and_a_number_names_its_page() {
    let corpus = Corpus::new(vec![
        entry(
            Category::History,
            "Mushishi v01.cbz",
            "/library/comics/Berserk/Mushishi v01.cbz",
        ),
        entry(
            Category::History,
            "Berserk v01.cbz",
            "/library/comics/Berserk",
        ),
        page(12, "img_00120.jpg"),
        page(120, "img_00012.jpg"),
        page(3, "cover12.png"),
    ]);
    assert_eq!(
        labels(&corpus, "berserk"),
        ["Berserk v01.cbz", "Mushishi v01.cbz"]
    );
    // The page whose number it is comes first, then names holding it.
    let twelve = labels(&corpus, "12");
    assert_eq!(twelve[0], "img_00120.jpg");
    assert_eq!(twelve.len(), 3);
    assert_eq!(labels(&corpus, "120")[0], "img_00012.jpg");
    assert_eq!(Query::parse("12a").number, None);
    assert_eq!(Query::parse(" 7 ").number, Some(7));
}

#[test]
fn a_leading_filter_keeps_one_category() {
    let corpus = Corpus::new(vec![
        entry(Category::History, "Saga", ""),
        entry(Category::Bookmark, "Saga", ""),
        entry(Category::Playlist, "Saga", ""),
        page(1, "Saga"),
    ]);
    let categories = |query: &str| {
        corpus
            .search(&Query::parse(query))
            .iter()
            .map(|hit| corpus.entries()[hit.index].category)
            .collect::<Vec<_>>()
    };
    for (query, only) in [
        ("h: saga", Category::History),
        ("b:saga", Category::Bookmark),
        ("L: saga", Category::Playlist),
        ("p: saga", Category::Page),
        ("hist: saga", Category::History),
        ("bookmarks: saga", Category::Bookmark),
        ("pl: saga", Category::Playlist),
        ("pa: saga", Category::Page),
        ("PAGES:", Category::Page),
    ] {
        assert_eq!(categories(query), [only], "{query}");
        assert_eq!(Query::parse(query).filter, Some(only), "{query}");
    }
    // A colon after anything else is part of what is searched for.
    assert_eq!(Query::parse("x: saga").filter, None);
    assert_eq!(Query::parse(": saga").filter, None);
    assert_eq!(categories("x: saga"), Vec::<Category>::new());
    // A drive letter and a URL scheme are searched for, not filters.
    for text in ["p:\\comics", "h://host/book", "b:/library"] {
        assert_eq!(Query::parse(text).filter, None, "{text}");
    }
    assert_eq!(categories("saga").len(), 4);
    assert_eq!(corpus.counts(), [1, 1, 1, 1]);
    for category in Category::ALL {
        assert!(!category.badge().is_empty());
        assert_eq!(filter(&category.key().to_string()), Some(category));
        assert_eq!(filter(category.name()), Some(category));
    }
    assert_eq!(
        filter("p"),
        Some(Category::Page),
        "the letter, not a prefix"
    );
    assert_eq!(filter("zz"), None);
}

#[test]
fn a_query_over_a_large_library_answers_inside_the_budget() {
    let corpus = Corpus::new(library(4000, 3000));
    assert_eq!(corpus.entries().len(), 4000 + 2000 * 2 + 3000);
    assert_eq!(corpus.counts(), [4000, 2000, 2000, 3000]);
    let mut timings = Vec::new();
    for query in [
        "v",
        "vin",
        "vinland saga v03",
        "frieren",
        "h: berserk",
        "img 0042",
        "2999",
        "chapter 101",
        "zzzz",
        "a",
    ] {
        let query = Query::parse(query);
        let start = Instant::now();
        let hits = corpus.search(&query);
        let took = start.elapsed();
        timings.push(took);
        assert!(
            took <= QUERY_BUDGET,
            "{query:?} took {took:?} over {} entries",
            corpus.entries().len()
        );
        // A ranking is the same every time.
        assert_eq!(corpus.search(&query), hits);
    }
    eprintln!(
        "quick-open query latency over {} entries: {timings:?}",
        corpus.entries().len()
    );
    let top = corpus.search(&Query::parse("vinland saga v03"));
    assert!(
        corpus.entries()[top[0].index]
            .label
            .starts_with("Vinland Saga v03")
    );
    let page = corpus.search(&Query::parse("2999"));
    assert_eq!(corpus.entries()[page[0].index].number, Some(2999));
}
