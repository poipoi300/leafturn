//! Reading a look pack's files without leaving its folder.
//!
//! A pack names its files with relative paths. Each one must stay inside the
//! pack: no absolute paths, drive prefixes, backslashes, `.` or `..`
//! components, and no symbolic links, so a shared pack cannot reach any other
//! file on the reader's machine.

use std::{
    fs,
    io::Read as _,
    path::{Path, PathBuf},
};

/// Why a relative path cannot name a file inside a pack, or `None` when it
/// can.
#[must_use]
pub fn unsafe_relative(relative: &str) -> Option<&'static str> {
    if relative.is_empty() {
        return Some("is empty");
    }
    if relative.contains('\0') {
        return Some("contains a NUL character");
    }
    if relative.contains('\\') || relative.contains(':') {
        return Some("must use / separators and no drive");
    }
    if relative.starts_with('/') {
        return Some("must be relative");
    }
    if relative
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Some("must not contain empty, . or .. parts");
    }
    None
}

/// Reads `relative` under `root`, a regular file of at most `limit` bytes.
///
/// Every part of the path is looked at before the reader descends into it,
/// and none may be a link, so the reader neither follows a link out of the
/// pack nor reports anything about where one points.
///
/// # Errors
///
/// Names the path and why it was refused: an unsafe path, a link, a path that
/// resolves outside `root`, something other than a file, an unreadable file
/// or one larger than `limit`.
pub fn read(root: &Path, relative: &str, limit: u64) -> Result<Vec<u8>, String> {
    let fail = |reason: String| format!("{relative}: {reason}");
    if let Some(reason) = unsafe_relative(relative) {
        return Err(fail(reason.into()));
    }
    let parts: Vec<&str> = relative.split('/').collect();
    let mut path = root.to_path_buf();
    for (index, part) in parts.iter().enumerate() {
        path.push(part);
        let metadata = fs::symlink_metadata(&path).map_err(|error| fail(error.to_string()))?;
        let last = index + 1 == parts.len();
        if metadata.file_type().is_symlink() {
            let linked = parts[..=index].join("/");
            return Err(if last {
                fail("is a link; look packs hold regular files".into())
            } else {
                fail(format!("{linked} is a link; look packs hold regular files"))
            });
        }
        if !last && !metadata.is_dir() {
            return Err(fail(format!(
                "{} is not a folder",
                parts[..=index].join("/")
            )));
        }
        if last && !metadata.is_file() {
            return Err(fail("is not a file".into()));
        }
        if last && metadata.len() > limit {
            return Err(fail(format!("is larger than {limit} bytes")));
        }
    }
    inside(root, &path).map_err(fail)?;
    read_limited(&path, limit).map_err(fail)
}

/// Reads the file at `path`, refusing it once it holds more than `limit`
/// bytes, however much the file grows while it is read.
///
/// # Errors
///
/// Why the file could not be read, or that it is larger than `limit`.
pub fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(limit.saturating_add(1)).read_to_end(&mut bytes))
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > limit {
        return Err(format!("is larger than {limit} bytes"));
    }
    Ok(bytes)
}

/// Whether `path` resolves inside `root`, through any linked folder.
fn inside(root: &Path, path: &Path) -> Result<(), String> {
    let root = fs::canonicalize(root).map_err(|error| error.to_string())?;
    let path = fs::canonicalize(path).map_err(|error| error.to_string())?;
    if path.starts_with(&root) {
        Ok(())
    } else {
        Err("resolves outside the look pack".into())
    }
}

/// The regular files directly in `root/folder`, sorted by name, and what was
/// skipped. A missing folder holds nothing.
pub fn list(root: &Path, folder: &str) -> (Vec<String>, Vec<String>) {
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    let path = root.join(folder);
    match fs::symlink_metadata(&path) {
        Err(_) => return (files, skipped),
        Ok(metadata) if !metadata.is_dir() => {
            skipped.push(format!("{folder}: is not a folder"));
            return (files, skipped);
        }
        Ok(_) => {}
    }
    let entries = match fs::read_dir(&path) {
        Ok(entries) => entries,
        Err(error) => {
            skipped.push(format!("{folder}: {error}"));
            return (files, skipped);
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        match entry.file_type() {
            Ok(kind) if kind.is_file() => files.push(name),
            Ok(kind) if kind.is_symlink() => {
                skipped.push(format!(
                    "{folder}/{name}: is a link; look packs hold regular files"
                ));
            }
            _ => {}
        }
    }
    files.sort();
    skipped.sort();
    (files, skipped)
}

/// `root/relative` for display.
pub fn display(root: &Path, relative: &str) -> PathBuf {
    root.join(relative)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_stops_past_its_limit() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("big.json");
        fs::write(&path, [b'x'; 9]).unwrap();
        assert_eq!(read_limited(&path, 9).unwrap().len(), 9);
        assert_eq!(
            read_limited(&path, 8).unwrap_err(),
            "is larger than 8 bytes"
        );
        assert!(read_limited(&folder.path().join("missing"), 8).is_err());
    }

    #[test]
    fn only_plain_relative_paths_are_safe() {
        for good in ["theme.json", "icons/a.svg", "spin/x/y.svg", "a..b.svg"] {
            assert_eq!(unsafe_relative(good), None, "{good}");
        }
        for (bad, reason) in [
            ("", "empty"),
            ("a\0b", "NUL"),
            ("..\\x", "separators"),
            ("C:x", "drive"),
            ("/etc/passwd", "relative"),
            ("../x.svg", ".."),
            ("a/./b", ". or .."),
            ("a//b", "empty"),
            ("a/", "empty"),
        ] {
            assert!(
                unsafe_relative(bad).is_some_and(|why| why.contains(reason)),
                "{bad}"
            );
        }
    }
}
