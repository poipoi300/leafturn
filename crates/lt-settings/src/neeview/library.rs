//! Library state files: history, bookmarks, bookshelf folders, quick access,
//! playlists and legacy page marks, staged as [`Records`].
//!
//! Shapes follow the 46.3 memento classes:
//! `BookHistoryCollectionMemento` (`NeeView/BookHistory/BookHistoryCollection.cs`),
//! `BookmarkCollectionMemento` and `BookmarkNode` (`NeeView/Bookamrk/BookmarkCollection.cs`),
//! `FolderConfigCollectionMemento` (`NeeView/FolderConfig/FolderConfigCollection.cs`),
//! `QuickAccessCollectionMemento` (`NeeView/SidePanels/Bookshelf/QuickAccessCollection.cs`)
//! and `PlaylistSource` (`NeeView/Playlist/`), with the version steps of
//! their `*Validator.cs` companions. The page-mark shape is `PagemarkNode`
//! from NeeView 39.5 (`NeeView/SidePanels/Pagemark/PagemarkCollection.cs`);
//! 46.3 no longer reads that file.

use std::collections::BTreeMap;

use lt_catalog::{
    library::{
        BookRecord, Bookmark, BookmarkFolder, FolderPath, FolderState, Located, LocatorKey,
        PlaylistItem, QuickAccess, Records, Resolution, Timestamp, TreeLeafId,
    },
    playlist::{DocumentError, FORMAT_NAME, FORMAT_VERSION, PlaylistFile},
};
use lt_core::book_setting::BookSetting;
use serde_json::{Map, Value};

use super::format::{FormatError, FormatVersion};
use super::paths::{Location, PathMap, Root, Scheme};
use super::props::{self, Memory};
use super::report::{Report, Why};
use super::source::{BOOKMARK, FOLDERS, HISTORY, PAGEMARK, QUICK_ACCESS};
use super::time::parse_instant;

/// `default(DateTime)`, which upstream omits when writing.
const DOTNET_MIN_TIME: Timestamp = Timestamp(-621_355_968_000_000_000);
/// The playlist upstream converts page marks into (`PlaylistConfig.PagemarkPlaylist`).
pub const PAGEMARK_PLAYLIST: &str = "Pagemark.nvpls";
const PLAYLIST_EXTENSION: &str = ".nvpls";

/// Records being staged, with the report and the mapping they are checked against.
pub(crate) struct Stage<'a> {
    pub records: Records,
    pub search_histories: BTreeMap<String, Vec<String>>,
    pub report: Report,
    map: &'a PathMap,
}

impl<'a> Stage<'a> {
    pub fn new(map: &'a PathMap) -> Self {
        Self {
            records: Records::default(),
            search_histories: BTreeMap::new(),
            report: Report::default(),
            map,
        }
    }

    /// Normalises a location, records how it resolves and returns its key.
    fn locate(&mut self, raw: &str) -> Option<Location> {
        let location = Location::parse(raw)?;
        if self.records.locations.contains_key(&location.key) {
            return Some(location);
        }
        let resolution = self.map.resolve(&location);
        if resolution == Resolution::Unresolved {
            match &location.root {
                Root::Drive(root) | Root::Share(root) => self.report.unresolved_root(root),
                Root::None => self.report.unresolvable_path(&location.key.0),
            }
        }
        let located = Located {
            original: raw.to_owned(),
            resolution,
        };
        self.records.locations.insert(location.key.clone(), located);
        Some(location)
    }
}

fn text<'v>(object: &'v Map<String, Value>, name: &str) -> Option<&'v str> {
    object.get(name).and_then(Value::as_str)
}

/// The objects of the list `parent[name]`, with their indexes. `at` is the
/// list's path in the file. A list of the wrong type, and each element that
/// is not an object, is reported instead of skipped.
fn objects<'v>(
    parent: &'v Map<String, Value>,
    name: &str,
    file: &str,
    at: &str,
    report: &mut Report,
) -> Vec<(usize, &'v Map<String, Value>)> {
    let elements = match parent.get(name) {
        None | Some(Value::Null) => return Vec::new(),
        Some(Value::Array(elements)) => elements,
        Some(other) => {
            report.unmapped(file, at, other, Why::WrongType { expected: "a list" });
            return Vec::new();
        }
    };
    let mut found = Vec::with_capacity(elements.len());
    for (index, element) in elements.iter().enumerate() {
        match element.as_object() {
            Some(object) => found.push((index, object)),
            None => report.unmapped(
                file,
                format!("{at}[{index}]"),
                element,
                Why::WrongType {
                    expected: "an object",
                },
            ),
        }
    }
    found
}

/// Whether a tree node is a folder: upstream's nodes are folders exactly
/// when `Children` is a list. A `Children` of any other type is reported.
fn is_folder(node: &Map<String, Value>, file: &str, at: &str, report: &mut Report) -> bool {
    match node.get("Children") {
        None | Some(Value::Null) => false,
        Some(Value::Array(_)) => true,
        Some(other) => {
            let expected = "a list";
            report.unmapped(
                file,
                format!("{at}.Children"),
                other,
                Why::WrongType { expected },
            );
            false
        }
    }
}

/// Reads a name the native catalog can use as a tree folder.
fn tree_folder_name<'v>(
    node: &'v Map<String, Value>,
    file: &str,
    at: &str,
    report: &mut Report,
) -> Option<&'v str> {
    let value = node.get("Name").unwrap_or(&Value::Null);
    let why = match value {
        Value::String(name) if !name.trim().is_empty() => return Some(name),
        Value::String(_) | Value::Null => Why::InvalidValue {
            expected: "a nonblank folder name",
        },
        _ => Why::WrongType {
            expected: "a folder name string",
        },
    };
    report.unmapped(file, format!("{at}.Name"), value, why);
    None
}

/// Reads an optional date property: absent is `default(DateTime)`, a date
/// without offset is reported and treated the same.
fn instant(
    object: &Map<String, Value>,
    name: &str,
    file: &str,
    at: &str,
    report: &mut Report,
) -> Option<Timestamp> {
    let value = object.get(name)?;
    let parsed = value.as_str().and_then(parse_instant);
    if parsed.is_none() {
        report.unmapped(file, format!("{at}.{name}"), value, Why::NoUtcOffset);
    }
    parsed
}

/// Pre-46 files keep per-book settings in a separate `Books` array.
fn legacy_books(
    document: &Map<String, Value>,
    format: &FormatVersion,
    file: &str,
    stage: &mut Stage<'_>,
) -> BTreeMap<LocatorKey, Memory> {
    let mut books = BTreeMap::new();
    let mut kept_wide_off = 0;
    for (index, book) in objects(document, "Books", file, "Books", &mut stage.report) {
        let at = format!("Books[{index}]");
        let Some(location) = text(book, "Path").and_then(|path| stage.locate(path)) else {
            stage
                .report
                .unmapped(file, at, &Value::Object(book.clone()), Why::EmptyTarget);
            continue;
        };
        let mut memory =
            props::from_legacy_book(book, file, &at, &mut stage.report, &mut kept_wide_off);
        if format.before(42, 0, 6) && location.path.ends_with(PLAYLIST_EXTENSION) {
            memory.setting.recursive_folder = false;
        }
        books.insert(location.key, memory);
    }
    if kept_wide_off > 0 {
        stage.report.note(format!(
            "{file}: legacy book records with wide-page support off: {kept_wide_off}; kept, although NeeView 46.3 turns it back on when it converts them"
        ));
    }
    books
}

fn memory_of(
    entry: &Map<String, Value>,
    key: &LocatorKey,
    legacy: &BTreeMap<LocatorKey, Memory>,
    file: &str,
    at: &str,
    report: &mut Report,
) -> Option<Memory> {
    if let Some(memory) = legacy.get(key) {
        return Some(memory.clone());
    }
    let page = text(entry, "Page")?;
    Some(props::from_props(
        page,
        text(entry, "Props"),
        file,
        at,
        report,
    ))
}

/// `History.json`. Returns the legacy `Folders` table when the file has one.
pub(crate) fn read_history(
    document: &Value,
    default_setting: &BookSetting,
    stage: &mut Stage<'_>,
) -> Result<Option<Map<String, Value>>, FormatError> {
    let format = FormatVersion::of(document, &["NeeView.History"])?;
    let Some(root) = document.as_object() else {
        return Err(FormatError::Missing);
    };
    let legacy = legacy_books(root, &format, HISTORY, stage);

    let mut staged = 0;
    for (index, item) in objects(root, "Items", HISTORY, "Items", &mut stage.report) {
        let at = format!("Items[{index}]");
        let Some(location) = text(item, "Path").and_then(|path| stage.locate(path)) else {
            stage
                .report
                .unmapped(HISTORY, at, &Value::Object(item.clone()), Why::EmptyTarget);
            continue;
        };
        let last_access = instant(item, "LastAccessTime", HISTORY, &at, &mut stage.report)
            .unwrap_or(DOTNET_MIN_TIME);
        // A history entry without settings opens with the configured default.
        let memory = memory_of(
            item,
            &location.key,
            &legacy,
            HISTORY,
            &at,
            &mut stage.report,
        )
        .unwrap_or_else(|| Memory {
            setting: default_setting.clone(),
            sort_seed: 0,
        });
        let record = BookRecord {
            setting: memory.setting,
            sort_seed: memory.sort_seed,
            last_access: Some(last_access),
        };
        let Some(existing) = stage.records.books.get(&location.key) else {
            stage.records.books.insert(location.key, record);
            staged += 1;
            continue;
        };
        stage.report.conflict(
            HISTORY,
            at,
            format!(
                "{} is listed twice; the more recent entry is kept",
                location.key.0
            ),
        );
        if record.last_access > existing.last_access {
            stage.records.books.insert(location.key, record);
        }
    }
    stage.report.count("history entries", staged);

    for name in [
        "BookshelfSearchHistory",
        "BookmarkSearchHistory",
        "BookHistorySearchHistory",
        "PageListSearchHistory",
        "SearchHistory",
    ] {
        match root.get(name) {
            None | Some(Value::Null) => {}
            Some(Value::Array(entries)) => {
                let mut words = Vec::new();
                for (index, entry) in entries.iter().enumerate() {
                    match entry.as_str() {
                        Some(word) => {
                            if !word.is_empty() && !words.iter().any(|seen| seen == word) {
                                words.push(word.to_owned());
                            }
                        }
                        None => stage.report.unmapped(
                            HISTORY,
                            format!("{name}[{index}]"),
                            entry,
                            Why::WrongType {
                                expected: "a string",
                            },
                        ),
                    }
                }
                if !words.is_empty() {
                    stage.report.count("search history entries", words.len());
                    stage.search_histories.insert(name.to_owned(), words);
                }
            }
            Some(other) => {
                stage
                    .report
                    .unmapped(HISTORY, name, other, Why::WrongType { expected: "a list" })
            }
        }
    }
    Ok(root.get("Folders").and_then(Value::as_object).cloned())
}

struct BookmarkWalk<'m> {
    legacy: &'m BTreeMap<LocatorKey, Memory>,
    occurrences: BTreeMap<(FolderPath, LocatorKey), usize>,
    /// Up to 46.0 alpha 1 folders had no entry time; upstream derives it.
    folder_times_from_children: bool,
    folders: usize,
    leaves: usize,
}

/// `Bookmark.json`. Returns the legacy `QuickAccess` object when the file has one.
pub(crate) fn read_bookmark(
    document: &Value,
    stage: &mut Stage<'_>,
) -> Result<Option<Value>, FormatError> {
    let format = FormatVersion::of(document, &["NeeView.Bookmark"])?;
    let Some(root) = document.as_object() else {
        return Err(FormatError::Missing);
    };
    let legacy = legacy_books(root, &format, BOOKMARK, stage);
    if format.before(44, 0, 0) {
        stage.report.note(format!(
            "{BOOKMARK}: written before 44.0; file order is kept, where NeeView 46.3 would re-sort each folder by entry time"
        ));
    }

    let mut walk = BookmarkWalk {
        legacy: &legacy,
        occurrences: BTreeMap::new(),
        folder_times_from_children: format.up_to(46, 0, 4065),
        folders: 0,
        leaves: 0,
    };
    if let Some(nodes) = root.get("Nodes").and_then(Value::as_object) {
        read_bookmark_children(nodes, &[], "Nodes", &mut walk, stage);
    }
    stage.report.count("bookmark folders", walk.folders);
    stage.report.count("bookmarks", walk.leaves);
    Ok(root
        .get("QuickAccess")
        .filter(|legacy| !legacy.is_null())
        .cloned())
}

fn read_bookmark_children(
    parent: &Map<String, Value>,
    folder: &[String],
    at: &str,
    walk: &mut BookmarkWalk<'_>,
    stage: &mut Stage<'_>,
) {
    let list = format!("{at}.Children");
    for (index, node) in objects(parent, "Children", BOOKMARK, &list, &mut stage.report) {
        let at = format!("{list}[{index}]");
        let mut entry_time = instant(node, "EntryTime", BOOKMARK, &at, &mut stage.report);

        if is_folder(node, BOOKMARK, &at, &mut stage.report) {
            let Some(name) = tree_folder_name(node, BOOKMARK, &at, &mut stage.report) else {
                continue;
            };
            let mut path = folder.to_vec();
            path.push(name.to_owned());
            let color = text(node, "Color").map(str::to_owned);
            if walk.folder_times_from_children {
                entry_time = node
                    .get("Children")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_object)
                    .filter(|child| !child.get("Children").is_some_and(Value::is_array))
                    .filter_map(|child| text(child, "EntryTime").and_then(parse_instant))
                    .max();
            }
            if stage
                .records
                .bookmark_folders
                .insert(
                    path.clone(),
                    BookmarkFolder {
                        position: index,
                        color,
                        entry_time,
                    },
                )
                .is_some()
            {
                stage.report.conflict(
                    BOOKMARK,
                    &at,
                    format!(
                        "folder {} appears twice; their contents are merged",
                        path.join("\\")
                    ),
                );
            } else {
                walk.folders += 1;
            }
            read_bookmark_children(node, &path, &at, walk, stage);
            continue;
        }

        let Some(location) = text(node, "Path").and_then(|path| stage.locate(path)) else {
            stage
                .report
                .unmapped(BOOKMARK, at, &Value::Object(node.clone()), Why::EmptyTarget);
            continue;
        };
        if let Some(memory) = memory_of(
            node,
            &location.key,
            walk.legacy,
            BOOKMARK,
            &at,
            &mut stage.report,
        ) {
            stage_bookmark_memory(&location.key, memory, &at, stage);
        }
        let occurrence = walk
            .occurrences
            .entry((folder.to_vec(), location.key.clone()))
            .or_default();
        let id = TreeLeafId {
            folder: folder.to_vec(),
            target: location.key,
            occurrence: *occurrence,
        };
        *occurrence += 1;
        let bookmark = Bookmark {
            position: index,
            name: text(node, "Name").map(str::to_owned),
            entry_time,
            unlinked: node
                .get("Invalid")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        };
        stage.records.bookmarks.insert(id, bookmark);
        walk.leaves += 1;
    }
}

/// History loads first and bookmarks second, and both write the one memory a
/// book has (`BookMementoCollection`), so the bookmark's settings win.
fn stage_bookmark_memory(key: &LocatorKey, memory: Memory, at: &str, stage: &mut Stage<'_>) {
    let last_access = match stage.records.books.get(key) {
        Some(existing) => {
            if existing.setting != memory.setting || existing.sort_seed != memory.sort_seed {
                stage.report.conflict(
                    "History.json, Bookmark.json",
                    at,
                    format!("{} is remembered differently by the two files; the bookmark's settings are kept, as NeeView loads it last", key.0),
                );
            }
            existing.last_access
        }
        None => None,
    };
    stage.records.books.insert(
        key.clone(),
        BookRecord {
            setting: memory.setting,
            sort_seed: memory.sort_seed,
            last_access,
        },
    );
}

/// `Foldres.json`.
pub(crate) fn read_folders(document: &Value, stage: &mut Stage<'_>) -> Result<(), FormatError> {
    FormatVersion::of(document, &["NeeView.Folders"])?;
    let Some(root) = document.as_object() else {
        return Err(FormatError::Missing);
    };
    for (index, unit) in objects(root, "Folders", FOLDERS, "Folders", &mut stage.report) {
        let place = text(unit, "Place").unwrap_or_default();
        let parameter = unit.get("Parameter").and_then(Value::as_object);
        let thumbnails = unit.get("Thumbs").and_then(Value::as_object);
        stage_folder(
            place,
            parameter,
            thumbnails,
            FOLDERS,
            &format!("Folders[{index}]"),
            stage,
        );
    }
    Ok(())
}

/// The `Folders` table pre-45 history files carry: place to parameter.
pub(crate) fn read_legacy_folders(folders: &Map<String, Value>, stage: &mut Stage<'_>) {
    for (place, parameter) in folders {
        stage_folder(
            place,
            parameter.as_object(),
            None,
            HISTORY,
            &format!("Folders[{place:?}]"),
            stage,
        );
    }
}

fn stage_folder(
    place: &str,
    parameter: Option<&Map<String, Value>>,
    thumbnails: Option<&Map<String, Value>>,
    file: &str,
    at: &str,
    stage: &mut Stage<'_>,
) {
    let Some(location) = stage.locate(place) else {
        stage
            .report
            .unmapped(file, at, &Value::from(place), Why::EmptyTarget);
        return;
    };
    let seed = parameter
        .and_then(|parameter| parameter.get("Seed"))
        .and_then(Value::as_i64)
        .and_then(|seed| i32::try_from(seed).ok());
    let state = FolderState {
        order: parameter
            .and_then(|parameter| text(parameter, "FolderOrder"))
            .map(str::to_owned),
        recursive: parameter
            .and_then(|parameter| parameter.get("IsFolderRecursive"))
            .and_then(Value::as_bool),
        seed: seed.unwrap_or(0),
        thumbnails: thumbnails
            .into_iter()
            .flatten()
            .filter_map(|(book, target)| Some((book.clone(), target.as_str()?.to_owned())))
            .collect(),
    };
    if stage
        .records
        .folders
        .insert(location.key.clone(), state)
        .is_some()
    {
        stage.report.conflict(
            file,
            at,
            format!(
                "{} is listed twice; the later entry is kept",
                location.key.0
            ),
        );
    } else {
        stage.report.count("folder states", 1);
    }
}

/// `QuicAccess.json`, or the `QuickAccess` object of a pre-46 `Bookmark.json`.
pub(crate) fn read_quick_access(
    document: &Value,
    file: &str,
    stage: &mut Stage<'_>,
) -> Result<(), FormatError> {
    if file == QUICK_ACCESS {
        FormatVersion::of(document, &["NeeView.QuickAccess"])?;
    }
    let Some(root) = document.as_object() else {
        return Err(FormatError::Missing);
    };
    let mut occurrences = BTreeMap::new();
    read_quick_access_children(root, "Items", &[], "Items", file, &mut occurrences, stage);
    Ok(())
}

fn read_quick_access_children(
    parent: &Map<String, Value>,
    list: &str,
    folder: &[String],
    at: &str,
    file: &str,
    occurrences: &mut BTreeMap<(FolderPath, LocatorKey), usize>,
    stage: &mut Stage<'_>,
) {
    for (index, node) in objects(parent, list, file, at, &mut stage.report) {
        let at = format!("{at}[{index}]");
        if is_folder(node, file, &at, &mut stage.report) {
            let Some(name) = tree_folder_name(node, file, &at, &mut stage.report) else {
                continue;
            };
            let mut path = folder.to_vec();
            path.push(name.to_owned());
            if stage
                .records
                .quick_access_folders
                .insert(path.clone(), index)
                .is_some()
            {
                stage.report.conflict(
                    file,
                    &at,
                    format!(
                        "folder {} appears twice; their contents are merged",
                        path.join("\\")
                    ),
                );
            } else {
                stage.report.count("quick access folders", 1);
            }
            read_quick_access_children(
                node,
                "Children",
                &path,
                &format!("{at}.Children"),
                file,
                occurrences,
                stage,
            );
            continue;
        }
        let Some(location) = text(node, "Path").and_then(|path| stage.locate(path)) else {
            stage
                .report
                .unmapped(file, at, &Value::Object(node.clone()), Why::EmptyTarget);
            continue;
        };
        let occurrence = occurrences
            .entry((folder.to_vec(), location.key.clone()))
            .or_default();
        let id = TreeLeafId {
            folder: folder.to_vec(),
            target: location.key,
            occurrence: *occurrence,
        };
        *occurrence += 1;
        let entry = QuickAccess {
            position: index,
            name: text(node, "Name").map(str::to_owned),
            search: location.search,
        };
        stage.records.quick_access.insert(id, entry);
        stage.report.count("quick access entries", 1);
    }
}

/// One `Playlists/*.nvpls` file, read as [`PlaylistFile::from_value`] reads
/// it for the catalog. A file NeeView cannot read is reported and stages
/// nothing; a `Format` stamp it cannot parse fails the dry run, as for every
/// other save file.
pub(crate) fn read_playlist(
    name: &str,
    document: &Value,
    stage: &mut Stage<'_>,
) -> Result<(), FormatError> {
    let file = format!("Playlists/{name}");
    let playlist = match PlaylistFile::from_value(document) {
        Ok(playlist) => playlist,
        Err(DocumentError::FormatType(_)) => return Err(FormatError::Missing),
        Err(DocumentError::FormatNumber(text)) => return Err(FormatError::NotNumeric { text }),
        Err(DocumentError::Shape {
            at,
            expected,
            found,
        }) => {
            stage
                .report
                .unmapped(&file, at, &found, Why::WrongType { expected });
            return Ok(());
        }
    };
    let format = &playlist.format;
    if format.name != FORMAT_NAME {
        stage.report.note(format!(
            "{file}: format {format} is another kind of file; NeeView reads it as a playlist"
        ));
    } else if format.version > FORMAT_VERSION {
        stage.report.note(format!(
            "{file}: format {format} is newer than 2.0.1; read as 2.0.1"
        ));
    }
    let mut items = Vec::new();
    for (index, item) in playlist.items.iter().enumerate() {
        let Some(location) = stage.locate(&item.path) else {
            stage.report.unmapped(
                &file,
                format!("Items[{index}]"),
                &document["Items"][index],
                Why::EmptyTarget,
            );
            continue;
        };
        items.push(PlaylistItem {
            target: location.key,
            name: item.given_name().map(str::to_owned),
            unlinked: item.invalid,
        });
    }
    stage.report.count("playlist entries", items.len());
    stage.report.count("playlists", 1);
    stage.records.playlists.insert(name.to_owned(), items);
    Ok(())
}

/// `Pagemark.json` of NeeView 37–38, staged as the playlist upstream
/// converted it to. An existing `Pagemark.nvpls` wins, as it did upstream.
pub(crate) fn read_pagemark(document: &Value, stage: &mut Stage<'_>) -> Result<(), FormatError> {
    FormatVersion::of(document, &["NeeView.Pagemark"])?;
    if stage.records.playlists.contains_key(PAGEMARK_PLAYLIST) {
        stage.report.conflict(PAGEMARK, "Nodes", format!("Playlists/{PAGEMARK_PLAYLIST} already exists; the page marks are not converted again"));
        return Ok(());
    }
    let mut items = Vec::new();
    if let Some(nodes) = document.get("Nodes").and_then(Value::as_object) {
        read_pagemark_node(nodes, "Nodes", &mut items, stage);
    }
    stage.report.count("page marks", items.len());
    stage
        .records
        .playlists
        .insert(PAGEMARK_PLAYLIST.to_owned(), items);
    Ok(())
}

fn read_pagemark_node(
    node: &Map<String, Value>,
    at: &str,
    items: &mut Vec<PlaylistItem>,
    stage: &mut Stage<'_>,
) {
    if is_folder(node, PAGEMARK, at, &mut stage.report) {
        let list = format!("{at}.Children");
        for (index, child) in objects(node, "Children", PAGEMARK, &list, &mut stage.report) {
            read_pagemark_node(child, &format!("{list}[{index}]"), items, stage);
        }
        return;
    }
    // `LoosePath.Combine(Path, EntryName)`, on the spelling the file has, so
    // that spelling is what gets recorded for relinking.
    let page = text(node, "Path")
        .filter(|book| Location::parse(book).is_some_and(|book| book.scheme == Scheme::File))
        .map(|book| match text(node, "EntryName").unwrap_or_default() {
            "" => book.to_owned(),
            entry => format!(
                "{}\\{}",
                book.trim_end_matches(['\\', '/']),
                entry.trim_start_matches(['\\', '/'])
            ),
        })
        .and_then(|page| stage.locate(&page));
    match page {
        Some(location) => items.push(PlaylistItem {
            target: location.key,
            name: text(node, "DispName").map(str::to_owned),
            unlinked: false,
        }),
        None => stage
            .report
            .unmapped(PAGEMARK, at, &Value::Object(node.clone()), Why::EmptyTarget),
    }
}
