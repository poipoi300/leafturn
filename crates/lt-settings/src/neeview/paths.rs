//! NeeView locations: Windows paths and `scheme:` queries, and their mapping
//! to this machine.
//!
//! Normalisation follows `QueryPath` (`NeeView/SidePanels/Bookshelf/QueryPath.cs`)
//! and `LoosePath`. One deliberate difference: upstream keeps whichever
//! spelling of a `\\server\share` root it met first in a session
//! (`NeeView/Book/UncPathTools.cs`); the key lower-cases that root so identity
//! does not depend on load order.

use std::collections::BTreeMap;

use lt_catalog::library::{LocatorKey, Resolution};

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

    /// The same location with further path components appended.
    #[must_use]
    pub fn join(&self, member: &str) -> Option<Self> {
        Self::parse(&format!(
            "{}\\{}",
            self.path.trim_end_matches('\\'),
            member.trim_start_matches(['\\', '/'])
        ))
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

/// Separator convention of the machine the import runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathStyle {
    /// `/`-separated paths.
    Posix,
    /// `\`-separated paths.
    Windows,
}

impl PathStyle {
    /// The convention of the running platform.
    #[must_use]
    pub fn native() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Posix
        }
    }

    fn separator(self) -> char {
        match self {
            Self::Posix => '/',
            Self::Windows => '\\',
        }
    }
}

/// A mapping rule that cannot be used.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PathMapError {
    /// The rule is not `<windows prefix>=<native path>`.
    #[error("mapping {rule:?} is not `<drive or share prefix>=<native path>`")]
    Syntax {
        /// The rule as given.
        rule: String,
    },
    /// The Windows side is not an absolute drive or share path.
    #[error("mapping source {from:?} is not a drive or `\\\\server\\share` path")]
    NotAbsolute {
        /// The Windows side of the rule.
        from: String,
    },
    /// Two rules map the same prefix.
    #[error("mapping source {from:?} is given twice")]
    Duplicate {
        /// The Windows side of the rule.
        from: String,
    },
}

/// Rules that translate Windows prefixes to native paths: `D:\Manga` → `/mnt/manga`.
#[derive(Clone, Debug)]
pub struct PathMap {
    style: PathStyle,
    /// Lower-cased Windows prefix to native target.
    rules: BTreeMap<String, String>,
}

impl PathMap {
    /// An empty map: every file location stays unresolved.
    #[must_use]
    pub fn new(style: PathStyle) -> Self {
        Self {
            style,
            rules: BTreeMap::new(),
        }
    }

    /// Adds a rule written as `D:\Manga=/mnt/manga`.
    pub fn add_rule(&mut self, rule: &str) -> Result<(), PathMapError> {
        let (from, to) = rule.split_once('=').ok_or_else(|| PathMapError::Syntax {
            rule: rule.to_owned(),
        })?;
        self.add(from, to)
    }

    /// Adds a rule mapping a Windows drive or share prefix to a native path.
    pub fn add(&mut self, from: &str, to: &str) -> Result<(), PathMapError> {
        let location = Location::parse(from)
            .filter(|location| {
                location.scheme == Scheme::File
                    && location.root != Root::None
                    && location.search.is_none()
            })
            .ok_or_else(|| PathMapError::NotAbsolute {
                from: from.to_owned(),
            })?;
        let prefix = location.path.trim_end_matches('\\').to_lowercase();
        let separator = self.style.separator();
        // A root keeps its separator: `/` and `C:\` are absolute, while `C:`
        // would mean the current directory of that drive.
        let trimmed = to.trim_end_matches(separator);
        let bare_drive = self.style == PathStyle::Windows
            && trimmed.len() == 2
            && trimmed.ends_with(':')
            && trimmed.starts_with(|letter: char| letter.is_ascii_alphabetic());
        let target = if trimmed.is_empty() || bare_drive {
            format!("{trimmed}{separator}")
        } else {
            trimmed.to_owned()
        };
        if self.rules.insert(prefix, target).is_some() {
            return Err(PathMapError::Duplicate {
                from: from.to_owned(),
            });
        }
        Ok(())
    }

    /// Maps a location. The longest matching prefix wins; matching ignores
    /// case, as Windows does, and only ends at a path separator.
    #[must_use]
    pub fn resolve(&self, location: &Location) -> Resolution {
        if location.scheme != Scheme::File {
            return Resolution::Virtual;
        }
        let lowered = location.path.to_lowercase();
        let matched = self
            .rules
            .iter()
            .filter(|(prefix, _)| {
                lowered
                    .strip_prefix(prefix.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
            })
            .max_by_key(|(prefix, _)| prefix.len());
        let Some((prefix, target)) = matched else {
            return Resolution::Unresolved;
        };

        let separator = self.style.separator();
        let mut native = target.clone();
        // Lower-casing can change a string's byte length, so the remainder is
        // counted in components, which it never changes.
        let consumed = prefix.split('\\').count();
        for component in location
            .path
            .split('\\')
            .skip(consumed)
            .filter(|component| !component.is_empty())
        {
            if !native.ends_with(separator) {
                native.push(separator);
            }
            native.push_str(component);
        }
        Resolution::Mapped(native)
    }

    /// The separator convention of the native side.
    #[must_use]
    pub fn style(&self) -> PathStyle {
        self.style
    }
}

/// What a probe found at a native path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// A file, which may be an archive holding further members.
    File,
    /// A directory.
    Directory,
}

/// Looks native paths up. Lets a dry run check mapped locations without this
/// crate deciding how the file system is reached.
pub trait Probe {
    /// What `native` names, or `None` when nothing is there.
    fn find(&self, native: &str) -> Option<Entry>;
}

/// Where a mapped location was found on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// The whole path exists.
    Whole,
    /// A leading part is a file; the rest names members inside it, such as
    /// entries of an archive.
    Container {
        /// The existing file.
        container: String,
        /// The remaining components, separated as the native path was.
        member: String,
    },
    /// No leading part is a file that could hold the rest.
    Missing,
}

/// Splits a mapped path at the file that holds its remainder.
///
/// NeeView writes a page inside an archive as one string, `D:\a.zip\001.jpg`;
/// only the file system can tell where the file ends and the member begins.
#[must_use]
pub fn locate(probe: &dyn Probe, native: &str, style: PathStyle) -> Found {
    if probe.find(native).is_some() {
        return Found::Whole;
    }
    let separator = style.separator();
    let mut end = native.len();
    while let Some(index) = native[..end].rfind(separator).filter(|&index| index > 0) {
        match probe.find(&native[..index]) {
            Some(Entry::File) => {
                return Found::Container {
                    container: native[..index].to_owned(),
                    member: native[index + 1..].to_owned(),
                };
            }
            // A directory that lacks the next component cannot hold the rest.
            Some(Entry::Directory) => return Found::Missing,
            None => end = index,
        }
    }
    Found::Missing
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(raw: &str) -> String {
        Location::parse(raw).unwrap().key.0
    }

    #[test]
    fn drive_paths_get_an_upper_case_letter_and_lose_trailing_separators() {
        assert_eq!(key(r"d:\Manga\Vol 1.zip\"), r"D:\Manga\Vol 1.zip");
        assert_eq!(key("d:/Manga/a.zip"), r"D:\Manga\a.zip");
        assert_eq!(key("c:"), r"C:\");
        assert_eq!(
            Location::parse(r"c:\x").unwrap().root,
            Root::Drive(r"C:\".into())
        );
    }

    #[test]
    fn share_roots_are_lower_cased_but_the_rest_keeps_its_case() {
        let location = Location::parse(r"\\NAS\Comics\Série\a.zip").unwrap();
        assert_eq!(location.key.0, r"\\nas\comics\Série\a.zip");
        assert_eq!(location.root, Root::Share(r"\\nas\comics".into()));
        assert_eq!(key(r"\\NAS\Comics"), r"\\nas\comics");
    }

    #[test]
    fn schemes_and_search_words_stay_in_the_key() {
        let query = Location::parse(r"bookmark:\Manga\Shonen?search=one piece").unwrap();
        assert_eq!(query.scheme, Scheme::Bookmark);
        assert_eq!(query.path, r"Manga\Shonen");
        assert_eq!(query.search.as_deref(), Some("one piece"));
        assert_eq!(query.key.0, r"bookmark:Manga\Shonen?search=one piece");
        assert_eq!(key("root:"), "root:");
        assert_eq!(key("<<root>>"), "root:");
        assert_eq!(key(r"D:\a?search= "), r"D:\a");
        assert_eq!(
            Location::parse("pagemark:").unwrap().scheme,
            Scheme::Pagemark
        );
    }

    #[test]
    fn empty_and_relative_inputs() {
        assert_eq!(Location::parse("  "), None);
        assert_eq!(Location::parse(r"\\"), None);
        let relative = Location::parse(r"sub\001.jpg").unwrap();
        assert_eq!(relative.root, Root::None);
        assert_eq!(Location::parse(r"\\lonely").unwrap().root, Root::None);
    }

    #[test]
    fn join_appends_archive_members() {
        let book = Location::parse(r"D:\a.zip").unwrap();
        assert_eq!(
            book.join(r"ch1\001.jpg").unwrap().key.0,
            r"D:\a.zip\ch1\001.jpg"
        );
        assert_eq!(
            Location::parse("c:").unwrap().join("x").unwrap().key.0,
            r"C:\x"
        );
    }

    #[test]
    fn longest_rule_wins_and_matching_ignores_case() {
        let mut map = PathMap::new(PathStyle::Posix);
        map.add_rule(r"D:\=/mnt/d").unwrap();
        map.add_rule(r"d:\manga=/srv/manga/").unwrap();
        map.add(r"\\NAS\Comics", "/net/comics").unwrap();
        map.add("E:", "/").unwrap();

        let resolve = |raw: &str| map.resolve(&Location::parse(raw).unwrap());
        assert_eq!(
            resolve(r"D:\Manga\Vol 1.zip\001.jpg"),
            Resolution::Mapped("/srv/manga/Vol 1.zip/001.jpg".into())
        );
        assert_eq!(
            resolve(r"D:\Mangas\a.zip"),
            Resolution::Mapped("/mnt/d/Mangas/a.zip".into())
        );
        assert_eq!(resolve(r"D:\"), Resolution::Mapped("/mnt/d".into()));
        assert_eq!(
            resolve(r"\\nas\comics\İstanbul\a.zip"),
            Resolution::Mapped("/net/comics/İstanbul/a.zip".into())
        );
        assert_eq!(resolve(r"E:\x\y"), Resolution::Mapped("/x/y".into()));
        assert_eq!(resolve(r"F:\x"), Resolution::Unresolved);
        assert_eq!(resolve(r"bookmark:\Manga"), Resolution::Virtual);
    }

    #[test]
    fn windows_targets_join_with_backslashes() {
        let mut map = PathMap::new(PathStyle::Windows);
        map.add(r"D:\Manga", r"E:\Library\").unwrap();
        map.add(r"F:\", r"C:\").unwrap();
        assert_eq!(map.style(), PathStyle::Windows);
        let resolve = |raw: &str| map.resolve(&Location::parse(raw).unwrap());
        assert_eq!(resolve(r"F:\"), Resolution::Mapped(r"C:\".into()));
        assert_eq!(
            resolve(r"F:\a\b.zip"),
            Resolution::Mapped(r"C:\a\b.zip".into())
        );
        assert_eq!(
            map.resolve(&Location::parse(r"D:\Manga\a.zip").unwrap()),
            Resolution::Mapped(r"E:\Library\a.zip".into())
        );
    }

    #[test]
    fn unusable_rules_are_rejected() {
        let mut map = PathMap::new(PathStyle::Posix);
        assert!(matches!(
            map.add_rule("no equals sign"),
            Err(PathMapError::Syntax { .. })
        ));
        assert!(matches!(
            map.add("Manga", "/mnt"),
            Err(PathMapError::NotAbsolute { .. })
        ));
        assert!(matches!(
            map.add("bookmark:x", "/mnt"),
            Err(PathMapError::NotAbsolute { .. })
        ));
        map.add(r"D:\", "/mnt/d").unwrap();
        assert!(matches!(
            map.add("d:", "/elsewhere"),
            Err(PathMapError::Duplicate { .. })
        ));
    }

    struct Disk(&'static [(&'static str, Entry)]);

    impl Probe for Disk {
        fn find(&self, native: &str) -> Option<Entry> {
            self.0
                .iter()
                .find(|(path, _)| *path == native)
                .map(|&(_, entry)| entry)
        }
    }

    #[test]
    fn locate_splits_a_path_at_the_file_that_holds_the_rest() {
        let probe = Disk(&[
            ("/mnt/d", Entry::Directory),
            ("/mnt/d/a.zip", Entry::File),
            ("/mnt/d/plain.jpg", Entry::File),
        ]);
        assert_eq!(
            locate(&probe, "/mnt/d/plain.jpg", PathStyle::Posix),
            Found::Whole
        );
        assert_eq!(locate(&probe, "/mnt/d", PathStyle::Posix), Found::Whole);
        assert_eq!(
            locate(&probe, "/mnt/d/a.zip/ch1/001.jpg", PathStyle::Posix),
            Found::Container {
                container: "/mnt/d/a.zip".into(),
                member: "ch1/001.jpg".into()
            }
        );
        assert_eq!(
            locate(&probe, "/mnt/d/absent.zip", PathStyle::Posix),
            Found::Missing
        );
        assert_eq!(
            locate(&probe, "/gone/b.zip", PathStyle::Posix),
            Found::Missing
        );
        assert_eq!(PathStyle::native().separator(), std::path::MAIN_SEPARATOR);
    }
}
