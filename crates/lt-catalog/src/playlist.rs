//! NeeView 46.3 playlists: the `Playlists/*.nvpls` file format and the marks
//! a playlist draws on the page slider of an open book.
//!
//! The format follows `PlaylistSource`, `PlaylistSourceItem`,
//! `PlaylistSourceTools`, `PlaylistSourceV1` and `PlaylistSourceValidator`
//! (`NeeView/Playlist/`, commit 686a433), written by System.Text.Json with
//! `UserSettingTools.CreateCommonSerializerOptions`: indented, relaxed
//! escaping, read-only properties left out, comments and trailing commas
//! accepted on read. The marks follow `BookPageMarker`, `PageMarkers` and
//! `PageMarkersViewModel` (`NeeView/Book/`, `NeeView/PageSelect/PageSlider/`).

use std::{
    cmp::Ordering,
    collections::HashMap,
    fmt::{self, Write as _},
};

use serde_json::{Map, Value};

/// The extension of a playlist file.
pub const EXTENSION: &str = ".nvpls";
/// The format family of current playlists.
pub const FORMAT_NAME: &str = "NeeView.Playlist";
/// The version this module writes, `VersionNumber.Playlist2_0_1`.
pub const FORMAT_VERSION: (i32, i32, i32) = (2, 0, 1);
/// The string-list format NeeView converts on read.
const LEGACY_FORMAT_NAME: &str = "NeeViewPlaylist.1";
/// 45.0 alpha 4 stamped playlists with its build number; NeeView reads them
/// as 2.0.0.
const ALPHA_STAMP: (i32, i32, i32) = (45, 0, 3981);
/// NeeView draws no mark at all once a book holds this many.
pub const SLIDER_MARK_LIMIT: usize = 1000;

/// A playlist file as NeeView reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaylistFile {
    /// The `Format` stamp the file carried, after NeeView's corrections.
    /// Writing always stamps [`FORMAT_NAME`] and [`FORMAT_VERSION`].
    pub format: PlaylistFormat,
    /// The entries in order. The same path may appear more than once; every
    /// entry is its own position.
    pub items: Vec<PlaylistFileItem>,
}

/// A `Format` stamp, as `FormatVersion` holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaylistFormat {
    /// The family: [`FORMAT_NAME`], unless the file is of another kind.
    pub name: String,
    /// Major, minor and build.
    pub version: (i32, i32, i32),
}

impl PlaylistFormat {
    /// The stamp of the format this module writes.
    #[must_use]
    pub fn current() -> Self {
        Self {
            name: FORMAT_NAME.to_owned(),
            version: FORMAT_VERSION,
        }
    }
}

impl fmt::Display for PlaylistFormat {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (major, minor, build) = self.version;
        write!(formatter, "{}/{major}.{minor}.{build}", self.name)
    }
}

/// One entry of a playlist file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaylistFileItem {
    /// The page or book as one NeeView path, which may run from a drive
    /// through an archive into its members.
    pub path: String,
    /// The user-given name exactly as stored; `None` shows the file name.
    pub name: Option<String>,
    /// NeeView found the target missing.
    pub invalid: bool,
}

impl PlaylistFileItem {
    /// The name the user gave the entry. A stored name equal to the path's
    /// file name is the one NeeView shows anyway, and its normal save
    /// stores that name for every entry, so it counts as none.
    #[must_use]
    pub fn given_name(&self) -> Option<&str> {
        self.name
            .as_deref()
            .filter(|&name| name != loose_file_name(&self.path))
    }
}

/// The last component of a NeeView or native path, as NeeView's
/// `LoosePath.GetFileName` takes it: either separator splits, and empty
/// components are skipped.
#[must_use]
pub fn loose_file_name(path: &str) -> &str {
    path.split(['\\', '/'])
        .rfind(|part| !part.is_empty())
        .unwrap_or_default()
}

/// Why a playlist file cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum PlaylistError {
    /// Not JSON, even with comments and trailing commas.
    #[error(transparent)]
    Json(#[from] lt_json::JsonError),
    /// JSON that NeeView cannot read as a playlist.
    #[error(transparent)]
    Document(#[from] DocumentError),
}

/// Why a JSON document is not a playlist NeeView reads. NeeView refuses the
/// whole file in each case.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum DocumentError {
    /// The `Format` stamp, given as this JSON text, is null or not a string.
    #[error("the playlist format {0} is not a string")]
    FormatType(String),
    /// A version component of the `Format` stamp is not an integer.
    #[error("unreadable playlist format {0:?}")]
    FormatNumber(String),
    /// A value has a type NeeView's serializer refuses.
    #[error("{at}: expected {expected}, found {found}")]
    Shape {
        /// Where in the document.
        at: String,
        /// What NeeView's serializer accepts there.
        expected: &'static str,
        /// The value found there.
        found: Value,
    },
}

impl PlaylistFile {
    /// A file in the current format.
    #[must_use]
    pub fn new(items: Vec<PlaylistFileItem>) -> Self {
        Self {
            format: PlaylistFormat::current(),
            items,
        }
    }

    /// Reads a playlist written by any NeeView that 46.3 reads: format
    /// 2.0.1, earlier 2.x files (whose UNC roots are normalized, as
    /// `PlaylistSourceValidator` does) and the `NeeViewPlaylist.1` string
    /// list. A missing `Format` reads as 2.0.1, the property's initializer;
    /// a later version reads as 2.0.1. Unknown properties are skipped.
    pub fn parse(bytes: &[u8]) -> Result<Self, PlaylistError> {
        Ok(Self::from_value(&lt_json::parse(bytes)?.0)?)
    }

    /// Reads a playlist document already parsed as JSON, as
    /// [`Self::parse`] does.
    ///
    /// A `Format` of another kind of file is read as a playlist too, as
    /// NeeView's release build reads it. Its UNC roots are normalized when
    /// its name sorts before `NeeView.Playlist`, which .NET decides with a
    /// culture-aware order; Leafturn compares the names ignoring case, lower
    /// case first on a tie.
    pub fn from_value(document: &Value) -> Result<Self, DocumentError> {
        let root = document
            .as_object()
            .ok_or_else(|| shape("$", "an object", document))?;
        let format = match root.get("Format") {
            None => (FORMAT_NAME.to_owned(), FORMAT_VERSION),
            Some(Value::String(text)) => parse_format(text)?,
            Some(other) => return Err(DocumentError::FormatType(other.to_string())),
        };
        let items = match root.get("Items") {
            None => &[][..],
            Some(Value::Array(items)) => items.as_slice(),
            Some(other) => return Err(shape("Items", "a list", other)),
        };
        let (name, number) = format;
        if name == LEGACY_FORMAT_NAME {
            return Ok(Self::new(legacy_items(items)?));
        }
        let number = if name == FORMAT_NAME && number == ALPHA_STAMP {
            (2, 0, 0)
        } else {
            number
        };
        let mut items = items
            .iter()
            .enumerate()
            .map(|(index, item)| read_item(index, item))
            .collect::<Result<Vec<_>, _>>()?;
        let older = if name == FORMAT_NAME {
            number < FORMAT_VERSION
        } else {
            sorts_before(&name, FORMAT_NAME)
        };
        if older {
            normalize_unc_roots(&mut items);
        }
        Ok(Self {
            format: PlaylistFormat {
                name,
                version: number,
            },
            items,
        })
    }

    /// Writes the file as NeeView 46.3 does: format 2.0.1, two-space
    /// indentation, CRLF line breaks and no final line break, `Name` when
    /// the item has one and `Invalid` only when true. NeeView's normal save
    /// gives every item a name, its file name when the user gave none.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        const BREAK: &str = "\r\n";
        let (major, minor, build) = FORMAT_VERSION;
        let mut text = String::new();
        text.push('{');
        text.push_str(BREAK);
        let _ = write!(
            text,
            "  \"Format\": {},",
            json_string(&format!("{FORMAT_NAME}/{major}.{minor}.{build}"))
        );
        text.push_str(BREAK);
        if self.items.is_empty() {
            text.push_str("  \"Items\": []");
        } else {
            text.push_str("  \"Items\": [");
            for (index, item) in self.items.iter().enumerate() {
                if index > 0 {
                    text.push(',');
                }
                text.push_str(BREAK);
                text.push_str("    {");
                text.push_str(BREAK);
                let mut properties = vec![format!("\"Path\": {}", json_string(&item.path))];
                if let Some(name) = &item.name {
                    properties.push(format!("\"Name\": {}", json_string(name)));
                }
                if item.invalid {
                    properties.push("\"Invalid\": true".to_owned());
                }
                for (position, property) in properties.iter().enumerate() {
                    if position > 0 {
                        text.push(',');
                        text.push_str(BREAK);
                    }
                    text.push_str("      ");
                    text.push_str(property);
                }
                text.push_str(BREAK);
                text.push_str("    }");
            }
            text.push_str(BREAK);
            text.push_str("  ]");
        }
        text.push_str(BREAK);
        text.push('}');
        text.into_bytes()
    }
}

fn shape(at: impl Into<String>, expected: &'static str, found: &Value) -> DocumentError {
    DocumentError::Shape {
        at: at.into(),
        expected,
        found: found.clone(),
    }
}

/// `FormatVersion.Parse`: `Name/major.minor.build`, missing parts 0, each
/// part an `int.Parse` integer, which may carry a sign and surrounding
/// white space.
fn parse_format(text: &str) -> Result<(String, (i32, i32, i32)), DocumentError> {
    let mut parts = text.trim().split('/');
    let name = parts.next().unwrap_or_default().trim().to_owned();
    let mut number = [0_i32; 3];
    if let Some(version) = parts.next() {
        for (slot, component) in number.iter_mut().zip(version.trim().split('.')) {
            *slot = component
                .trim()
                .parse()
                .map_err(|_| DocumentError::FormatNumber(text.to_owned()))?;
        }
    }
    Ok((name, (number[0], number[1], number[2])))
}

/// `string.Compare(name, other, StringComparison.InvariantCulture) < 0`,
/// approximated: the names compared ignoring case, and on a tie the first
/// difference in case decides, lower case first.
fn sorts_before(name: &str, other: &str) -> bool {
    match name.to_lowercase().cmp(&other.to_lowercase()) {
        Ordering::Equal => name
            .chars()
            .zip(other.chars())
            .find(|(mine, theirs)| mine != theirs)
            .is_some_and(|(mine, _)| mine.is_lowercase()),
        order => order == Ordering::Less,
    }
}

/// `PlaylistSourceV1.Items`: plain paths. The converted playlist takes the
/// 2.0.1 initializer, so its UNC roots are left as written.
fn legacy_items(items: &[Value]) -> Result<Vec<PlaylistFileItem>, DocumentError> {
    items
        .iter()
        .enumerate()
        .map(|(index, item)| match item {
            Value::String(path) => Ok(PlaylistFileItem {
                path: path.clone(),
                name: None,
                invalid: false,
            }),
            other => Err(shape(format!("Items[{index}]"), "a path string", other)),
        })
        .collect()
}

/// One `PlaylistSourceItem`. Properties are applied in document order, as
/// the deserializer calls the setters, so an `Invalid` before a `Path` that
/// changes the path is cleared, as `Path`'s setter clears it.
fn read_item(index: usize, item: &Value) -> Result<PlaylistFileItem, DocumentError> {
    let at = |name: &str| format!("Items[{index}].{name}");
    let object: &Map<String, Value> = item
        .as_object()
        .ok_or_else(|| shape(format!("Items[{index}]"), "an object", item))?;
    let mut entry = PlaylistFileItem {
        path: String::new(),
        name: None,
        invalid: false,
    };
    for (key, value) in object {
        match key.as_str() {
            "Path" => {
                let path = value
                    .as_str()
                    .ok_or_else(|| shape(at("Path"), "a string", value))?;
                if entry.path != path {
                    path.clone_into(&mut entry.path);
                    entry.invalid = false;
                }
            }
            "Name" => {
                entry.name = match value {
                    Value::Null => None,
                    Value::String(name) => Some(name.clone()),
                    _ => return Err(shape(at("Name"), "a string or null", value)),
                };
            }
            "Invalid" => {
                entry.invalid = value
                    .as_bool()
                    .ok_or_else(|| shape(at("Invalid"), "a boolean", value))?;
            }
            _ => {}
        }
    }
    Ok(entry)
}

/// `UncPathTools.ConvertPathToNormalized` over one file: each `\\server\share`
/// root takes the spelling first met. NeeView's cache spans a session; the
/// catalog's location keys lower-case the root in any case.
fn normalize_unc_roots(items: &mut [PlaylistFileItem]) {
    let mut first: HashMap<String, String> = HashMap::new();
    for item in items {
        let Some(root) = unc_root(&item.path) else {
            continue;
        };
        match first.get(&root.to_lowercase()) {
            Some(spelling) => {
                let rest = after_utf16_units(&item.path, spelling.encode_utf16().count());
                let normalized = format!("{spelling}{rest}");
                // Through `Path`'s setter, which clears `Invalid` on a change.
                if normalized != item.path {
                    item.path = normalized;
                    item.invalid = false;
                }
            }
            None => {
                first.insert(root.to_lowercase(), root);
            }
        }
    }
}

/// `UncPathTools.GetUncPart`.
fn unc_root(path: &str) -> Option<String> {
    if !path.starts_with(r"\\") {
        return None;
    }
    let mut parts = path.trim_start_matches('\\').split('\\');
    match (parts.next(), parts.next()) {
        (Some(server), Some(share)) => Some(format!(r"\\{server}\{share}")),
        _ => None,
    }
}

/// `string.Substring(units)`, counting UTF-16 code units as .NET does.
fn after_utf16_units(text: &str, units: usize) -> &str {
    let mut counted = 0;
    for (index, character) in text.char_indices() {
        if counted >= units {
            return &text[index..];
        }
        counted += character.len_utf16();
    }
    ""
}

/// A JSON string as `JavaScriptEncoder.UnsafeRelaxedJsonEscaping` writes
/// it: quotes and backslashes escaped, short escapes for the usual
/// controls, `\uXXXX` with upper-case digits for other control characters,
/// the line and paragraph separators and every character outside the Basic
/// Multilingual Plane, everything else as UTF-8.
fn json_string(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len() + 2);
    escaped.push('"');
    for character in text.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\u{8}' => escaped.push_str("\\b"),
            '\u{c}' => escaped.push_str("\\f"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            character if escapes_as_unicode(character) => {
                let mut units = [0_u16; 2];
                for unit in character.encode_utf16(&mut units) {
                    let _ = write!(escaped, "\\u{unit:04X}");
                }
            }
            _ => escaped.push(character),
        }
    }
    escaped.push('"');
    escaped
}

/// Whether .NET's relaxed JSON encoder writes `character` as `\uXXXX`:
/// controls, separators other than U+0020, private use, U+FEFF and
/// everything outside the Basic Multilingual Plane. It also escapes code
/// points its Unicode tables leave unassigned, which are written as they are.
const fn escapes_as_unicode(character: char) -> bool {
    matches!(
        character,
        '\u{0}'..='\u{1f}'
            | '\u{7f}'..='\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{e000}'..='\u{f8ff}'
            | '\u{feff}'
            | '\u{10000}'..
    )
}

/// Which way to look for the next mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Towards the first page.
    Backward,
    /// Towards the last page.
    Forward,
}

/// The playlist marks on the page slider of an open book: the pages that
/// entries of the current playlist resolved to.
///
/// Entries that name the same page share one mark, as their decode is
/// shared; each still counts towards [`SLIDER_MARK_LIMIT`], as NeeView
/// counts the entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SliderMarks {
    page_count: usize,
    pages: Vec<usize>,
    entries: usize,
}

impl SliderMarks {
    /// The marks of entries that resolved to `pages` ordinals in a book of
    /// `page_count` pages, in the order the reader shows them. An ordinal
    /// past the end is not a page of this book and is left out.
    #[must_use]
    pub fn new(page_count: usize, pages: impl IntoIterator<Item = usize>) -> Self {
        let mut marked: Vec<usize> = pages
            .into_iter()
            .filter(|&page| page < page_count)
            .collect();
        let entries = marked.len();
        marked.sort_unstable();
        marked.dedup();
        Self {
            page_count,
            pages: marked,
            entries,
        }
    }

    /// The marked page ordinals, ascending and without repeats.
    #[must_use]
    pub fn pages(&self) -> &[usize] {
        &self.pages
    }

    /// Whether `page` is marked, as the current page's playlist toggle shows.
    #[must_use]
    pub fn is_marked(&self, page: usize) -> bool {
        self.pages.binary_search(&page).is_ok()
    }

    /// Where each mark sits along the track, from 0 at the first page to 1
    /// at the last, mirrored when the slider runs right to left. The view
    /// maps these into the track between the thumb's half-widths. Like
    /// NeeView, nothing is drawn for a single page or for
    /// [`SLIDER_MARK_LIMIT`] entries or more.
    #[must_use]
    pub fn track_positions(&self, reversed: bool) -> Vec<f64> {
        if self.page_count < 2 || self.entries >= SLIDER_MARK_LIMIT {
            return Vec::new();
        }
        let last = self.page_count - 1;
        self.pages
            .iter()
            .map(|&page| {
                let value = if reversed { last - page } else { page };
                fraction(value, last)
            })
            .collect()
    }

    /// Whether the in-book playlist commands can run: some page is marked,
    /// or the first and last pages count as marks.
    #[must_use]
    pub fn can_move(&self, include_terminal: bool) -> bool {
        !self.pages.is_empty() || include_terminal
    }

    /// The page `PrevPlaylistItemInBook` or `NextPlaylistItemInBook` goes to
    /// from `current`: the nearest mark in `direction`, wrapping to the far
    /// end when `wrap` is set, with the first and last pages counting as
    /// marks when `include_terminal` is set. `None` when there is nowhere to
    /// go, including in a book of fewer than two pages.
    #[must_use]
    pub fn near(
        &self,
        current: usize,
        direction: Direction,
        wrap: bool,
        include_terminal: bool,
    ) -> Option<usize> {
        if self.page_count < 2 {
            return None;
        }
        let mut candidates = self.pages.clone();
        if include_terminal {
            if candidates.first() != Some(&0) {
                candidates.insert(0, 0);
            }
            if candidates.last() != Some(&(self.page_count - 1)) {
                candidates.push(self.page_count - 1);
            }
        }
        match direction {
            Direction::Forward => candidates
                .iter()
                .find(|&&page| page > current)
                .or_else(|| wrap.then(|| candidates.first()).flatten()),
            Direction::Backward => candidates
                .iter()
                .rev()
                .find(|&&page| page < current)
                .or_else(|| wrap.then(|| candidates.last()).flatten()),
        }
        .copied()
    }
}

/// `value / last`. Page ordinals are far below 2^52, so both are exact.
fn fraction(value: usize, last: usize) -> f64 {
    value as f64 / last as f64
}

#[cfg(test)]
mod tests;
