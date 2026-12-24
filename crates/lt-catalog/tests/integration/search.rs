//! Library search over every kind of record: what matches, what each result
//! shows and how results rank.

use super::common;

use std::collections::BTreeMap;

use common::{absolute, spelled};
use lt_catalog::{
    library::{FolderState, Timestamp},
    store::{
        Catalog, MatchQuality, NewEntry, SearchHit, SearchKind, SearchQuery, SearchResult,
        StoreError,
    },
};

fn catalog() -> (tempfile::TempDir, Catalog) {
    let directory = tempfile::tempdir().unwrap();
    let catalog = Catalog::open(&directory.path().join("library.sqlite")).unwrap();
    (directory, catalog)
}

fn search(catalog: &Catalog, text: &str) -> Vec<SearchResult> {
    catalog.search(&SearchQuery::new(text)).unwrap()
}

/// Each result's kind, title and quality, in rank order.
fn ranked(results: &[SearchResult]) -> Vec<(SearchKind, &str, MatchQuality)> {
    results
        .iter()
        .map(|result| (result.hit.kind(), result.title.as_str(), result.quality))
        .collect()
}

/// Puts a native book in history at `access`.
fn read_at(catalog: &mut Catalog, path: &str, access: i64) {
    catalog
        .write(|writer| {
            let book = writer.native_book(&absolute(path))?;
            writer.set_history(book, Some(Timestamp(access)))
        })
        .unwrap();
}

#[test]
fn a_query_without_words_finds_nothing() {
    let (_directory, mut catalog) = catalog();
    read_at(&mut catalog, "/library/anything.zip", 1);
    for text in ["", "   ", "\t\n"] {
        assert!(SearchQuery::new(text).is_empty());
        assert_eq!(search(&catalog, text), []);
    }
    assert!(!SearchQuery::new(" a ").is_empty());
}

#[test]
fn every_kind_of_record_is_found_with_its_kind_title_and_detail() {
    let (_directory, mut catalog) = catalog();
    let (history, (node, marked), folder, shelf, quick, config, playlist, (entry, named)) = catalog
        .write(|writer| {
            let history = writer.native_book(&absolute("/library/a/moon-history.zip"))?;
            writer.set_history(history, Some(Timestamp(5)))?;
            let marked = writer.native_book(&absolute("/library/b/vol1.zip"))?;
            let node = writer.add_bookmark(None, marked, Some("Moon mark"), Timestamp(7))?;
            let folder = writer.add_bookmark_folder(None, "Moon folder", None)?;
            let shelf = writer.add_quick_access_folder(None, "Moon shelf", None)?;
            let place = writer.native_location(&absolute("/library/moon-quick"))?;
            let quick = writer.add_quick_access(None, place, None, None)?;
            let config = writer.native_location(&absolute("/library/moon-config"))?;
            writer.set_folder_config(
                config,
                Some(&FolderState {
                    order: Some("FileName".into()),
                    recursive: None,
                    seed: 0,
                    thumbnails: BTreeMap::new(),
                }),
            )?;
            let playlist = writer.create_playlist("Moon list.nvpls")?;
            let page = writer.native_location(&absolute("/library/c/001.jpg"))?;
            let named = writer.native_location(&absolute("/library/c/moon-page.jpg"))?;
            let entries = writer.insert_entries(
                playlist,
                None,
                &[
                    NewEntry {
                        location: page,
                        name: Some("Moon cover".into()),
                        unlinked: false,
                    },
                    NewEntry {
                        location: named,
                        name: None,
                        unlinked: false,
                    },
                ],
            )?;
            Ok((
                history,
                (node, marked),
                folder,
                shelf,
                quick,
                config,
                playlist,
                (entries[0], entries[1]),
            ))
        })
        .unwrap();

    let results = search(&catalog, "moon");
    let shown: Vec<_> = results
        .iter()
        .map(|result| (result.hit, result.title.as_str(), result.detail.as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            (
                SearchHit::History(history),
                "moon-history.zip",
                spelled("/library/a/moon-history.zip").as_str()
            ),
            (
                SearchHit::Bookmark { node, book: marked },
                "Moon mark",
                spelled("/library/b/vol1.zip").as_str()
            ),
            (SearchHit::BookmarkFolder(folder), "Moon folder", ""),
            (SearchHit::QuickAccess(shelf), "Moon shelf", ""),
            (
                SearchHit::QuickAccess(quick),
                "moon-quick",
                spelled("/library/moon-quick").as_str()
            ),
            (
                SearchHit::Folder(config),
                "moon-config",
                spelled("/library/moon-config").as_str()
            ),
            (
                SearchHit::Playlist(playlist),
                "Moon list",
                "Moon list.nvpls"
            ),
            (
                SearchHit::PlaylistEntry { playlist, entry },
                "Moon cover",
                spelled("/library/c/001.jpg").as_str()
            ),
            (
                SearchHit::PlaylistEntry {
                    playlist,
                    entry: named
                },
                "moon-page.jpg",
                spelled("/library/c/moon-page.jpg").as_str()
            ),
        ]
    );
    assert!(
        results
            .iter()
            .all(|result| result.quality == MatchQuality::Prefix)
    );
    let recency: Vec<_> = results.iter().map(|result| result.recency).collect();
    assert_eq!(recency[..3], [Some(Timestamp(5)), Some(Timestamp(7)), None]);
    assert!(recency[3..].iter().all(Option::is_none));
}

#[test]
fn results_rank_by_how_well_the_title_matches_before_recency() {
    let (_directory, mut catalog) = catalog();
    read_at(&mut catalog, "/library/one piece/cover.jpg", 50);
    read_at(&mut catalog, "/library/x/piece of one.zip", 40);
    read_at(&mut catalog, "/library/x/the one piece.zip", 30);
    read_at(&mut catalog, "/library/x/one piece 2.zip", 20);
    read_at(&mut catalog, "/library/x/One Piece", 10);
    read_at(&mut catalog, "/library/x/one.zip", 60);

    let results = search(&catalog, "  one\tPIECE ");
    assert_eq!(
        ranked(&results),
        [
            (SearchKind::History, "One Piece", MatchQuality::Exact),
            (SearchKind::History, "one piece 2.zip", MatchQuality::Prefix),
            (
                SearchKind::History,
                "the one piece.zip",
                MatchQuality::Phrase
            ),
            (SearchKind::History, "piece of one.zip", MatchQuality::Words),
            (SearchKind::History, "cover.jpg", MatchQuality::Detail),
        ],
        "every word must match, and quality outranks the newer access"
    );
}

#[test]
fn equal_matches_rank_by_kind_then_recency_then_title_then_identity() {
    let (_directory, mut catalog) = catalog();
    read_at(&mut catalog, "/library/a/Moon", 10);
    read_at(&mut catalog, "/library/b/moon", 20);
    let (first, second) = catalog
        .write(|writer| {
            writer.add_bookmark_folder(None, "moon", None)?;
            writer.add_bookmark_folder(None, "Moon", None)?;
            let one = writer.native_book(&absolute("/library/one.zip"))?;
            let two = writer.native_book(&absolute("/library/two.zip"))?;
            let first = writer.add_bookmark(None, one, Some("Moon"), Timestamp(3))?;
            let second = writer.add_bookmark(None, two, Some("Moon"), Timestamp(3))?;
            Ok((first, second))
        })
        .unwrap();

    let results = search(&catalog, "MOON");
    let exact = MatchQuality::Exact;
    assert_eq!(
        ranked(&results),
        [
            (SearchKind::History, "moon", exact),
            (SearchKind::History, "Moon", exact),
            (SearchKind::Bookmark, "Moon", exact),
            (SearchKind::Bookmark, "Moon", exact),
            (SearchKind::BookmarkFolder, "Moon", exact),
            (SearchKind::BookmarkFolder, "moon", exact),
        ],
        "the newer access first, an undated folder by its title as written"
    );
    let bookmarks: Vec<_> = results
        .iter()
        .filter_map(|result| match result.hit {
            SearchHit::Bookmark { node, .. } => Some(node),
            _ => None,
        })
        .collect();
    assert_eq!(bookmarks, [first, second], "equal places by identity");
    assert_eq!(
        search(&catalog, "moon"),
        results,
        "the same query lists the same results in the same order"
    );
}

#[test]
fn equal_undated_matches_rank_by_title_ignoring_case_then_as_written() {
    let (_directory, mut catalog) = catalog();
    catalog
        .write(|writer| {
            for name in ["B moon", "a moon", "A moon"] {
                writer.add_bookmark_folder(None, name, None)?;
            }
            Ok(())
        })
        .unwrap();
    let titles: Vec<_> = search(&catalog, "moon")
        .into_iter()
        .map(|result| result.title)
        .collect();
    assert_eq!(titles, ["A moon", "a moon", "B moon"]);
}

#[test]
fn words_match_in_any_order_ignoring_case_and_separator_spelling() {
    let (_directory, mut catalog) = catalog();
    catalog
        .write(|writer| {
            let book = writer.neeview_book(r"D:\Comics\Été\Tome.zip", None)?;
            writer.set_history(book, Some(Timestamp(1)))
        })
        .unwrap();

    for (text, quality) in [
        ("TOME.ZIP", MatchQuality::Exact),
        ("comics/été", MatchQuality::Detail),
        ("ÉTÉ tome", MatchQuality::Detail),
        (r"d:\comics", MatchQuality::Detail),
    ] {
        let results = search(&catalog, text);
        assert_eq!(
            ranked(&results),
            [(SearchKind::History, "Tome.zip", quality)],
            "{text}"
        );
        assert_eq!(results[0].detail, r"D:\Comics\Été\Tome.zip");
    }
    assert_eq!(search(&catalog, "comics missing"), []);
}

#[test]
fn a_search_can_be_limited_to_some_kinds() {
    let (_directory, mut catalog) = catalog();
    read_at(&mut catalog, "/library/moon.zip", 1);
    catalog
        .write(|writer| writer.create_playlist("moon.nvpls").map(drop))
        .unwrap();

    let query = SearchQuery::new("moon").kinds([SearchKind::Playlist]);
    assert_eq!(
        ranked(&catalog.search(&query).unwrap()),
        [(SearchKind::Playlist, "moon", MatchQuality::Exact)]
    );
    let none = SearchQuery::new("moon").kinds([]);
    assert_eq!(catalog.search(&none).unwrap(), []);
    assert_eq!(search(&catalog, "moon").len(), 2);
}

#[test]
fn folders_show_the_folders_that_hold_them_and_match_through_them() {
    let (_directory, mut catalog) = catalog();
    catalog
        .write(|writer| {
            let comics = writer.add_bookmark_folder(None, "Comics", None)?;
            let manga = writer.add_bookmark_folder(Some(comics), "Manga", None)?;
            writer.add_bookmark_folder(Some(manga), "Seinen", None)?;
            let shelf = writer.add_quick_access_folder(None, "Shelf", None)?;
            writer.add_quick_access_folder(Some(shelf), "Inner", None)?;
            Ok(())
        })
        .unwrap();

    let details = |text| -> Vec<(String, String, MatchQuality)> {
        search(&catalog, text)
            .into_iter()
            .map(|result| (result.title, result.detail, result.quality))
            .collect()
    };
    assert_eq!(
        details("comics"),
        [
            ("Comics".into(), String::new(), MatchQuality::Exact),
            ("Manga".into(), "Comics".into(), MatchQuality::Detail),
            ("Seinen".into(), "Comics/Manga".into(), MatchQuality::Detail),
        ]
    );
    assert_eq!(
        details(r"comics\manga sei"),
        [("Seinen".into(), "Comics/Manga".into(), MatchQuality::Detail)]
    );
    assert_eq!(
        details("inner"),
        [("Inner".into(), "Shelf".into(), MatchQuality::Exact)]
    );
}

#[test]
fn a_folder_cycle_or_a_missing_parent_is_reported_as_corruption() {
    let (directory, mut catalog) = catalog();
    let (outer, inner, shelf) = catalog
        .write(|writer| {
            let outer = writer.add_bookmark_folder(None, "Outer", None)?;
            let inner = writer.add_bookmark_folder(Some(outer), "Inner", None)?;
            let shelf = writer.add_quick_access_folder(None, "Shelf", None)?;
            Ok((outer, inner, shelf))
        })
        .unwrap();
    let raw = rusqlite::Connection::open(directory.path().join("library.sqlite")).unwrap();
    raw.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
    raw.execute(
        "UPDATE bookmark_node SET parent_id = ?1 WHERE id = ?2",
        [inner.get(), outer.get()],
    )
    .unwrap();
    raw.execute(
        "UPDATE quick_access_node SET parent_id = 999 WHERE id = ?1",
        [shelf.get()],
    )
    .unwrap();

    let only = |kind| catalog.search(&SearchQuery::new("e").kinds([kind]));
    assert!(matches!(
        only(SearchKind::BookmarkFolder),
        Err(StoreError::Corrupt {
            table: "bookmark_node",
            ..
        })
    ));
    assert!(matches!(
        only(SearchKind::QuickAccess),
        Err(StoreError::Corrupt {
            table: "quick_access_node",
            ..
        })
    ));
    assert!(only(SearchKind::Bookmark).unwrap().is_empty());
}
