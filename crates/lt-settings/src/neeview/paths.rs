//! NeeView path mapping for the machine that runs an import.

use std::collections::BTreeMap;

use lt_catalog::library::Resolution;
pub use lt_catalog::neeview_location::{Location, Root, Scheme};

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

const MAX_RULES: usize = 256;
const MAX_PATH_BYTES: usize = 4096;

fn clean_components(path: &str, separator: char) -> bool {
    !path.contains('\0')
        && !path
            .split(separator)
            .any(|part| part.trim_end_matches(' ') == "..")
}

fn native_target(path: &str, style: PathStyle) -> Option<String> {
    let target = match style {
        PathStyle::Posix => path.to_owned(),
        PathStyle::Windows => path.replace('/', "\\"),
    };
    let absolute = match style {
        PathStyle::Posix => target.starts_with('/'),
        PathStyle::Windows => {
            let drive = matches!(target.as_bytes(), [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic());
            let share = target.strip_prefix("\\\\").is_some_and(|rest| {
                let mut parts = rest.split('\\');
                matches!((parts.next(), parts.next()), (Some(server), Some(share))
                    if !matches!(server, "" | "." | "?" | "..") && !matches!(share, "" | "." | ".."))
            });
            drive || share
        }
    };
    (absolute && clean_components(&target, style.separator())).then_some(target)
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
    /// The target is not an absolute native path.
    #[error("mapping target {to:?} must be a native absolute path without parent components")]
    InvalidTarget {
        /// The target as given.
        to: String,
    },
    /// A rule or the rule list exceeds its size limit.
    #[error(
        "a path map accepts at most {MAX_RULES} rules of at most {MAX_PATH_BYTES} bytes per path"
    )]
    Limit,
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
        if rule.len() > 2 * MAX_PATH_BYTES + 1 {
            return Err(PathMapError::Limit);
        }
        let (from, to) = rule.split_once('=').ok_or_else(|| PathMapError::Syntax {
            rule: rule.to_owned(),
        })?;
        self.add(from, to)
    }

    /// Adds a rule mapping a Windows drive or share prefix to a native path.
    pub fn add(&mut self, from: &str, to: &str) -> Result<(), PathMapError> {
        if from.len() > MAX_PATH_BYTES || to.len() > MAX_PATH_BYTES {
            return Err(PathMapError::Limit);
        }
        let location = Location::parse(from)
            .filter(|location| {
                location.scheme == Scheme::File
                    && location.root != Root::None
                    && location.search.is_none()
                    && clean_components(&location.path, '\\')
            })
            .ok_or_else(|| PathMapError::NotAbsolute {
                from: from.to_owned(),
            })?;
        let prefix = location.path.trim_end_matches('\\').to_lowercase();
        let target = native_target(to, self.style)
            .ok_or_else(|| PathMapError::InvalidTarget { to: to.to_owned() })?;
        if self.rules.contains_key(&prefix) {
            return Err(PathMapError::Duplicate {
                from: from.to_owned(),
            });
        }
        if self.rules.len() == MAX_RULES {
            return Err(PathMapError::Limit);
        }
        self.rules.insert(prefix, target);
        Ok(())
    }

    /// Maps a location. The longest matching prefix wins; matching ignores
    /// case, as Windows does, and only ends at a path separator.
    #[must_use]
    pub fn resolve(&self, location: &Location) -> Resolution {
        if location.scheme != Scheme::File {
            return Resolution::Virtual;
        }
        if location.path.len() > MAX_PATH_BYTES || !clean_components(&location.path, '\\') {
            return Resolution::Unresolved;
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
        let trimmed = target.trim_end_matches(separator);
        let mut native =
            if trimmed.is_empty() || (self.style == PathStyle::Windows && trimmed.ends_with(':')) {
                format!("{trimmed}{separator}")
            } else {
                trimmed.to_owned()
            };
        // Lower-casing can change a string's byte length, so the remainder is
        // counted in components, which it never changes.
        let consumed = prefix.split('\\').count();
        for component in location
            .path
            .split('\\')
            .skip(consumed)
            .filter(|component| !component.is_empty())
        {
            if self.style == PathStyle::Windows
                && (component.contains(':') || component.ends_with(['.', ' ']))
            {
                return Resolution::Unresolved;
            }
            if !native.ends_with(separator) {
                native.push(separator);
            }
            native.push_str(component);
        }
        if native.len() > MAX_PATH_BYTES {
            return Resolution::Unresolved;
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
    fn mapping_targets_have_to_be_absolute_in_the_chosen_style() {
        let mut posix = PathMap::new(PathStyle::Posix);
        assert!(matches!(
            posix.add(r"D:\", "mnt/comics"),
            Err(PathMapError::InvalidTarget { .. })
        ));
        assert!(posix.add(r"D:\", "/mnt/comics").is_ok());

        let mut windows = PathMap::new(PathStyle::Windows);
        assert!(matches!(
            windows.add(r"D:\", r"E:Comics"),
            Err(PathMapError::InvalidTarget { .. })
        ));
        assert!(windows.add(r"D:\", r"E:\Comics").is_ok());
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
