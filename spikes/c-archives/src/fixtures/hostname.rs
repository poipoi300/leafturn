//! Names a Windows-compatible volume accepts.
//!
//! Names stored inside an archive are bytes and may be anything. A name the
//! generators write to the host file system is a different matter: Windows, and
//! Linux's `ntfs3` mounted with `windows_names`, answer `EINVAL` to reserved
//! device names (`CON`, `NUL`, `COM1`..., with or without an extension),
//! trailing dots or spaces, control characters and `<>:"/\|?*`. The generators
//! therefore build every host path with [`join`], which applies those rules on
//! every platform, so a bad name fails on a contributor's Linux machine with a
//! message that names the component instead of passing locally and failing on
//! the Windows lane.
//!
//! The rules are deliberately a superset of what `ntfs3` rejects: it accepts
//! `COM0` and `CON .txt`, which Windows documents as reserved, so those are
//! refused here too.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

/// Longest component, in UTF-16 code units, that NTFS stores.
const MAX_COMPONENT_UNITS: usize = 255;

/// Characters Windows never allows in a component, besides control characters.
const FORBIDDEN: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// Why a component cannot be created on a Windows-compatible volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The component is empty.
    Empty,
    /// The component is `.` or `..`, which name directories rather than files.
    DotComponent,
    /// The component holds one of `<>:"/\|?*`.
    ForbiddenCharacter(char),
    /// The component holds a control character below U+0020.
    ControlCharacter(u32),
    /// The component ends in a dot or a space.
    TrailingDotOrSpace,
    /// The part before the first dot is a reserved device name.
    ReservedDeviceName,
    /// The component is longer than 255 UTF-16 code units.
    TooLong,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "is empty"),
            Self::DotComponent => write!(f, "is a dot component"),
            Self::ForbiddenCharacter(c) => write!(f, "contains {c:?}, which Windows forbids"),
            Self::ControlCharacter(c) => write!(f, "contains the control character U+{c:04X}"),
            Self::TrailingDotOrSpace => write!(f, "ends in a dot or a space"),
            Self::ReservedDeviceName => write!(f, "is a reserved device name"),
            Self::TooLong => write!(f, "is longer than {MAX_COMPONENT_UNITS} UTF-16 units"),
        }
    }
}

/// Whether the part of `component` before its first dot, ignoring trailing
/// spaces, is a name Windows reserves for a device, whatever the extension.
fn is_reserved_device(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    // COM0..COM9 and LPT0..LPT9, plus the superscript digits Windows lists.
    let mut chars = stem.chars();
    let prefix: String = chars.by_ref().take(3).collect();
    matches!(prefix.as_str(), "COM" | "LPT")
        && matches!(
            (chars.next(), chars.next()),
            (Some('0'..='9' | '¹' | '²' | '³'), None)
        )
}

/// Checks one path component.
///
/// # Errors
///
/// The first rule the component breaks.
pub fn check_component(component: &str) -> Result<(), Refusal> {
    if component.is_empty() {
        return Err(Refusal::Empty);
    }
    if component == "." || component == ".." {
        return Err(Refusal::DotComponent);
    }
    if component.encode_utf16().count() > MAX_COMPONENT_UNITS {
        return Err(Refusal::TooLong);
    }
    for c in component.chars() {
        if u32::from(c) < 0x20 {
            return Err(Refusal::ControlCharacter(u32::from(c)));
        }
        if FORBIDDEN.contains(&c) {
            return Err(Refusal::ForbiddenCharacter(c));
        }
    }
    if component.ends_with(['.', ' ']) {
        return Err(Refusal::TrailingDotOrSpace);
    }
    if is_reserved_device(component) {
        return Err(Refusal::ReservedDeviceName);
    }
    Ok(())
}

/// Checks a relative path written with `/` separators, component by component.
///
/// # Errors
///
/// An `InvalidInput` error that names the path, the component and the rule.
pub fn check_relative(relative: &str) -> io::Result<()> {
    for component in relative.split('/') {
        check_component(component).map_err(|refusal| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("host path {relative:?}: component {component:?} {refusal}"),
            )
        })?;
    }
    Ok(())
}

/// `base` joined with `relative`, once every component of `relative` passes
/// [`check_component`]. `base` is the caller's directory and is not checked.
///
/// # Errors
///
/// An `InvalidInput` error when a component of `relative` is not a valid
/// Windows name.
pub fn join(base: &Path, relative: &str) -> io::Result<PathBuf> {
    check_relative(relative)?;
    Ok(base.join(relative))
}

/// Every path under `root`, relative and `/`-separated, that breaks a rule.
///
/// This walks what is on disk, so it sees only what remains: transient
/// scratch files are covered by building their paths with [`join`].
///
/// # Errors
///
/// Any IO error from reading a directory.
pub fn invalid_paths_under(root: &Path) -> io::Result<Vec<String>> {
    fn walk(dir: &Path, prefix: &str, bad: &mut Vec<String>) -> io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let relative = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if let Err(refusal) = check_component(&name) {
                bad.push(format!("{relative} ({refusal})"));
            }
            if entry.file_type()?.is_dir() {
                walk(&entry.path(), &relative, bad)?;
            }
        }
        Ok(())
    }
    let mut bad = Vec::new();
    walk(root, "", &mut bad)?;
    bad.sort();
    Ok(bad)
}

#[cfg(test)]
mod tests {
    use super::super::manifest::testing::ScratchDir;
    use super::*;

    fn refused(name: &str) -> Refusal {
        check_component(name).unwrap_err()
    }

    #[test]
    fn reserved_device_names_are_refused_with_or_without_an_extension() {
        // Every one of these was answered EINVAL by ntfs3 with windows_names.
        for name in [
            "CON",
            "con",
            "Con.txt",
            "PRN.png",
            "aux",
            "AUX.tar.gz",
            "NUL",
            "nul.",
            "COM1",
            "com9.x",
            "LPT1",
            "lpt9.a",
            "con.x.y",
        ] {
            assert!(check_component(name).is_err(), "{name}");
        }
        for name in [
            "CON", "con.txt", "PRN.png", "aux", "COM1", "com9.x", "LPT9.a",
        ] {
            assert_eq!(refused(name), Refusal::ReservedDeviceName, "{name}");
        }
    }

    #[test]
    fn names_ntfs3_accepts_but_windows_documents_as_reserved_are_refused() {
        for name in [
            "COM0", "lpt0", "CONIN$", "CONOUT$", "COM¹", "LPT³", "CON .txt", "nul  ",
        ] {
            assert!(check_component(name).is_err(), "{name}");
        }
    }

    #[test]
    fn names_that_merely_start_like_a_device_are_accepted() {
        for name in [
            "conx",
            "console.png",
            "com10",
            "COM",
            "lpt",
            "xcon",
            "a.con",
            "comic.zip",
        ] {
            assert_eq!(check_component(name), Ok(()), "{name}");
        }
    }

    #[test]
    fn trailing_dots_and_spaces_are_refused_but_leading_ones_are_not() {
        assert_eq!(refused("x."), Refusal::TrailingDotOrSpace);
        assert_eq!(refused("x "), Refusal::TrailingDotOrSpace);
        assert_eq!(refused("x. ."), Refusal::TrailingDotOrSpace);
        assert_eq!(check_component(" x"), Ok(()));
        assert_eq!(check_component(".hidden"), Ok(()));
    }

    #[test]
    fn control_and_forbidden_characters_are_refused() {
        assert_eq!(refused("a\u{0}b"), Refusal::ControlCharacter(0));
        assert_eq!(refused("a\u{1f}b"), Refusal::ControlCharacter(0x1f));
        assert_eq!(refused("a\nb"), Refusal::ControlCharacter(0x0a));
        for c in ['<', '>', ':', '"', '/', '\\', '|', '?', '*'] {
            assert_eq!(
                refused(&format!("a{c}b")),
                Refusal::ForbiddenCharacter(c),
                "{c}"
            );
        }
        // ntfs3 accepts DEL, and so does Windows.
        assert_eq!(check_component("a\u{7f}b"), Ok(()));
    }

    #[test]
    fn empty_dot_and_overlong_components_are_refused() {
        assert_eq!(refused(""), Refusal::Empty);
        assert_eq!(refused("."), Refusal::DotComponent);
        assert_eq!(refused(".."), Refusal::DotComponent);
        assert_eq!(check_component(&"a".repeat(255)), Ok(()));
        assert_eq!(refused(&"a".repeat(256)), Refusal::TooLong);
        // 128 astral characters are 256 UTF-16 units but only 128 chars.
        assert_eq!(refused(&"😀".repeat(128)), Refusal::TooLong);
    }

    #[test]
    fn the_non_ascii_names_the_fixtures_use_are_ordinary_host_names() {
        for name in ["第01巻", "①はじめに.png", "髙橋.png", "ｶﾀｶﾅ.png", "é.png"]
        {
            assert_eq!(check_component(name), Ok(()), "{name}");
        }
    }

    #[test]
    fn every_refusal_explains_itself() {
        for refusal in [
            Refusal::Empty,
            Refusal::DotComponent,
            Refusal::ForbiddenCharacter('?'),
            Refusal::ControlCharacter(1),
            Refusal::TrailingDotOrSpace,
            Refusal::ReservedDeviceName,
            Refusal::TooLong,
        ] {
            assert!(!refusal.to_string().is_empty());
        }
    }

    #[test]
    fn join_checks_each_component_of_a_relative_path() {
        let base = Path::new("base");
        assert_eq!(
            join(base, "p/00000.jpg").unwrap(),
            Path::new("base").join("p/00000.jpg")
        );
        for bad in ["p/aux.jpg", "p//x", "p/x.", "../x", "a\\b", "p/NUL"] {
            let error = join(base, bad).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{bad}");
            assert!(error.to_string().contains(&format!("{bad:?}")), "{error}");
        }
    }

    /// The fixture scripts write `rar/`, `encrypted/`, `nested-rar.zip` and a
    /// scratch member. Their file names are literals, which this reads back.
    #[test]
    fn the_python_fixture_scripts_name_only_windows_valid_files() {
        let scripts = [
            include_str!("../../scripts/fetch_rar_samples.py"),
            include_str!("../../scripts/make_extra_fixtures.py"),
        ];
        let mut names = std::collections::BTreeSet::new();
        for script in scripts {
            for literal in script.split('"').skip(1).step_by(2) {
                let plain = !literal.contains(|c: char| c.is_whitespace() || c == '{');
                let file_like = [".zip", ".7z", ".rar", ".jpg", ".json"]
                    .iter()
                    .any(|extension| literal.ends_with(extension))
                    || literal.starts_with("test_read_format")
                    || ["rar", "encrypted"].contains(&literal);
                if plain && file_like {
                    names.insert(literal);
                }
            }
        }
        // The scan must keep seeing the names it exists to check.
        for known in [
            "nested-rar.zip",
            "aes256.zip",
            "headers.7z",
            "page.jpg",
            "rar-samples.manifest.json",
            "test_read_format_rar5_stored",
            "encrypted",
        ] {
            assert!(names.contains(known), "{known}: {names:?}");
        }
        for name in names {
            check_relative(name).unwrap_or_else(|error| panic!("{error}"));
        }
    }

    // Win32 silently drops a trailing dot instead of refusing it, so only a
    // POSIX file system can create the names this test needs.
    #[cfg(unix)]
    #[test]
    fn a_tree_walk_reports_each_invalid_path_even_when_this_platform_allows_it() {
        let dir = ScratchDir::new("hostname-walk");
        std::fs::create_dir_all(dir.path().join("ok/sub")).unwrap();
        std::fs::write(dir.path().join("ok/sub/fine.zip"), b"").unwrap();
        assert_eq!(
            invalid_paths_under(dir.path()).unwrap(),
            Vec::<String>::new()
        );
        // Plain POSIX file systems create these; ntfs3 with windows_names does
        // not. Where the platform refuses one the walk has nothing to find, so
        // the test only asserts what it could create.
        let mut created = Vec::new();
        for name in ["ok/aux.png", "ok/sub/trailing.", "ok/bad?name"] {
            if std::fs::write(dir.path().join(name), b"").is_ok() {
                created.push(name);
            }
        }
        let found = invalid_paths_under(dir.path()).unwrap();
        assert_eq!(found.len(), created.len(), "{found:?}");
        for name in created {
            assert!(
                found.iter().any(|f| f.starts_with(name)),
                "{name}: {found:?}"
            );
        }
    }
}
