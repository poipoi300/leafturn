//! Paths the catalog's integration tests share.

use std::path::PathBuf;

/// The absolute path that the Unix-style `path` names on this platform:
/// `path` itself on Unix, and the same folders on drive `C:` on Windows.
pub fn absolute(path: &str) -> PathBuf {
    if cfg!(windows) {
        format!("C:{}", path.replace('/', r"\")).into()
    } else {
        path.into()
    }
}

/// How the catalog spells [`absolute`]`(path)`.
pub fn spelled(path: &str) -> String {
    absolute(path).to_str().unwrap().to_owned()
}
