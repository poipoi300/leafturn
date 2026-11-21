//! Canonical identity for NeeView Windows paths and `scheme:` queries.
//!
//! Normalisation follows `QueryPath` (`NeeView/SidePanels/Bookshelf/QueryPath.cs`)
//! and `LoosePath`. One deliberate difference: upstream keeps whichever
//! spelling of a `\\server\share` root it met first in a session
//! (`NeeView/Book/UncPathTools.cs`); the key lower-cases that root so identity
//! does not depend on load order.

use crate::library::LocatorKey;

const SEARCH_MARKER: &str = "?search=";
const SHELF_ROOT_PLACE: &str = "<<root>>";
const ASCII_SPACES: [char; 6] = ['\u{9}', '\u{A}', '\u{B}', '\u{C}', '\u{D}', ' '];

/// What kind of place a location names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    /// A file-system path, possibly continuing into archive members.
    File,
    /// The bookshelf root.
    Root,
    /// A folder of the bookmark tree.
    Bookmark,
    /// A folder of the quick-access tree.
    QuickAccess,
    /// The scripts folder.
    Script,
    /// The page-mark list of NeeView 38 and earlier.
    Pagemark,
}

impl Scheme {
    const PREFIXES: [(&'static str, Self); 6] = [
        ("file:", Self::File),
        ("root:", Self::Root),
        ("bookmark:", Self::Bookmark),
        ("quickaccess:", Self::QuickAccess),
        ("script:", Self::Script),
        ("pagemark:", Self::Pagemark),
    ];
}

/// The volume a file location starts from.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Root {
    /// A drive letter, upper-cased: `D:\`.
    Drive(String),
    /// A network share, lower-cased: `\\server\share`.
    Share(String),
    /// Neither; the path is relative or malformed.
    None,
}

/// A normalised location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    /// Identity: the normalised path, with scheme and search words when present.
    pub key: LocatorKey,
    /// Kind of place.
    pub scheme: Scheme,
    /// Normalised path without scheme or search words. Empty for a scheme root.
    pub path: String,
    /// Search words that followed `?search=`.
    pub search: Option<String>,
    /// Volume of a [`Scheme::File`] location.
    pub root: Root,
}

impl Location {
    /// Normalises a location string. `None` when it names nothing.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        // `FolderConfigCollection` files the bookshelf root under this literal.
        let raw = if raw == SHELF_ROOT_PLACE {
            "root:"
        } else {
            raw
        };
        let (rest, search) = match raw.find(SEARCH_MARKER) {
            Some(index) => (&raw[..index], Some(&raw[index + SEARCH_MARKER.len()..])),
            None => (raw, None),
        };
        let search = search
            .filter(|words| !words.trim().is_empty())
            .map(str::to_owned);
        let (rest, scheme) = Scheme::PREFIXES
            .iter()
            .find_map(|&(prefix, scheme)| rest.strip_prefix(prefix).map(|rest| (rest, scheme)))
            .unwrap_or((rest, Scheme::File));

        let trimmed = rest.replace('/', "\\");
        let trimmed = trimmed.trim_matches(ASCII_SPACES).trim_end_matches('\\');
        let (path, root) = match scheme {
            Scheme::File => normalize_file(trimmed),
            _ => (trimmed.trim_start_matches('\\').to_owned(), Root::None),
        };
        if path.is_empty() && scheme == Scheme::File {
            return None;
        }

        let mut key = match scheme {
            Scheme::File => path.clone(),
            _ => {
                let prefix = Scheme::PREFIXES
                    .iter()
                    .find(|&&(_, candidate)| candidate == scheme)
                    .map_or("", |&(prefix, _)| prefix);
                format!("{prefix}{path}")
            }
        };
        if let Some(words) = &search {
            key.push_str(SEARCH_MARKER);
            key.push_str(words);
        }
        Some(Self {
            key: LocatorKey(key),
            scheme,
            path,
            search,
            root,
        })
    }
}

fn normalize_file(trimmed: &str) -> (String, Root) {
    let after_slashes = trimmed.trim_start_matches('\\');
    let mut characters = after_slashes.chars();
    if let (Some(letter), Some(':')) = (characters.next(), characters.next())
        && letter.is_ascii_alphabetic()
    {
        let drive = format!("{}:\\", letter.to_ascii_uppercase());
        let rest = characters.as_str();
        let path = if rest.is_empty() {
            drive.clone()
        } else {
            format!("{}:{rest}", letter.to_ascii_uppercase())
        };
        return (path, Root::Drive(drive));
    }
    if let Some(unc) = trimmed.strip_prefix("\\\\") {
        let mut parts = unc.splitn(3, '\\');
        if let (Some(server), Some(share)) = (parts.next(), parts.next())
            && !server.is_empty()
            && !share.is_empty()
        {
            let root = format!("\\\\{}\\{}", server.to_lowercase(), share.to_lowercase());
            let path = match parts.next() {
                Some(rest) => format!("{root}\\{rest}"),
                None => root.clone(),
            };
            return (path, Root::Share(root));
        }
    }
    (trimmed.to_owned(), Root::None)
}
