//! A record of what a generator produced, with a content hash.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

/// Describes one generated fixture file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Catalogue name, for example `zip-10k`.
    pub id: String,
    /// File name inside the fixture directory.
    pub file: String,
    /// Apparent size in bytes (a sparse file's holes count).
    pub bytes: u64,
    /// Lower-case hex SHA-256 of the file's content.
    pub sha256: String,
    /// Entries the generator wrote, when known.
    pub entries: Option<u64>,
    /// Generator parameters, so the file can be regenerated.
    pub params: serde_json::Value,
    /// The tool that produced the archive when it was not this crate.
    pub tool: Option<String>,
}

/// Hashes `path` in 1 MiB steps.
///
/// # Errors
///
/// Any IO error from reading the file.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 1 << 20];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

impl Manifest {
    /// Hashes the file at `dir/file` and records it.
    ///
    /// # Errors
    ///
    /// Any IO error from reading the file.
    pub fn describe(
        id: &str,
        dir: &Path,
        file: &str,
        entries: Option<u64>,
        params: serde_json::Value,
        tool: Option<String>,
    ) -> io::Result<Self> {
        let path = dir.join(file);
        Ok(Self {
            id: id.to_owned(),
            file: file.to_owned(),
            bytes: std::fs::metadata(&path)?.len(),
            sha256: sha256_file(&path)?,
            entries,
            params,
            tool,
        })
    }

    /// Writes `<dir>/<id>.manifest.json`.
    ///
    /// # Errors
    ///
    /// Any IO or serialisation error.
    pub fn write(&self, dir: &Path) -> io::Result<()> {
        let text = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        let path = super::hostname::join(dir, &format!("{}.manifest.json", self.id))?;
        std::fs::write(path, text + "\n")
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);

    /// A scratch directory under the system temp dir, removed on drop.
    pub struct ScratchDir(PathBuf);

    impl ScratchDir {
        pub fn new(label: &str) -> Self {
            let unique = NEXT.fetch_add(1, Ordering::SeqCst);
            let path = super::super::hostname::join(
                &std::env::temp_dir(),
                &format!("lt-spike-c-{label}-{}-{unique}", std::process::id()),
            )
            .unwrap();
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::ScratchDir;
    use super::*;

    #[test]
    fn sha256_of_a_known_string_matches_the_published_digest() {
        let dir = ScratchDir::new("sha");
        std::fs::write(dir.path().join("abc"), b"abc").unwrap();
        assert_eq!(
            sha256_file(&dir.path().join("abc")).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_manifest_round_trips_through_its_file() {
        let dir = ScratchDir::new("manifest");
        std::fs::write(dir.path().join("a.zip"), b"hello").unwrap();
        let manifest = Manifest::describe(
            "demo",
            dir.path(),
            "a.zip",
            Some(3),
            serde_json::json!({"seed": 1}),
            Some("7-Zip test".into()),
        )
        .unwrap();
        manifest.write(dir.path()).unwrap();
        let text = std::fs::read_to_string(dir.path().join("demo.manifest.json")).unwrap();
        let parsed: Manifest = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, manifest);
        assert_eq!(parsed.bytes, 5);
    }

    #[test]
    fn describing_a_missing_file_fails() {
        let dir = ScratchDir::new("missing");
        let error =
            Manifest::describe("x", dir.path(), "none", None, serde_json::Value::Null, None)
                .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }
}
