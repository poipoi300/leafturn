//! The offline crate sources flatpak-builder needs, generated from
//! `Cargo.lock` so the Flatpak builds exactly the locked crates without
//! network access.

use serde::Deserialize;
use serde_json::{Value, json};

const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";
const VENDOR: &str = "cargo/vendor";

#[derive(Deserialize)]
struct Lock {
    #[serde(default)]
    package: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    version: String,
    source: Option<String>,
    checksum: Option<String>,
}

/// Why the sources could not be generated.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SourcesError {
    /// `Cargo.lock` is not valid TOML.
    #[error("Cargo.lock: {0}")]
    Lock(String),
    /// A package comes from somewhere other than crates.io.
    #[error("{0}: only crates.io packages can be vendored for the Flatpak, not {1}")]
    Source(String, String),
    /// A crates.io package has no checksum to pin it.
    #[error("{0}: has no checksum in Cargo.lock")]
    Unpinned(String),
}

/// The flatpak-builder source list for every crates.io package in `lock`,
/// with the Cargo configuration that points the build at the vendored copies.
pub fn sources(lock: &str) -> Result<Value, SourcesError> {
    let lock: Lock = toml::from_str(lock).map_err(|error| SourcesError::Lock(error.to_string()))?;
    let mut sources = Vec::new();
    for package in lock.package {
        let label = format!("{} {}", package.name, package.version);
        let Some(source) = package.source else {
            continue; // A workspace member, built from the checkout.
        };
        if source != CRATES_IO {
            return Err(SourcesError::Source(label, source));
        }
        let checksum = package.checksum.ok_or(SourcesError::Unpinned(label))?;
        let (name, version) = (&package.name, &package.version);
        let dest = format!("{VENDOR}/{name}-{version}");
        sources.push(json!({
            "type": "archive",
            "archive-type": "tar-gzip",
            "url": format!("https://static.crates.io/crates/{name}/{name}-{version}.crate"),
            "sha256": checksum,
            "dest": dest,
        }));
        sources.push(json!({
            "type": "inline",
            "contents": json!({ "package": checksum, "files": {} }).to_string(),
            "dest": dest,
            "dest-filename": ".cargo-checksum.json",
        }));
    }
    sources.push(json!({
        "type": "inline",
        "contents": format!(
            "[source.vendored-sources]\ndirectory = \"{VENDOR}\"\n\n[source.crates-io]\nreplace-with = \"vendored-sources\"\n"
        ),
        "dest": "cargo",
        "dest-filename": "config.toml",
    }));
    Ok(Value::Array(sources))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = r#"
version = 4

[[package]]
name = "leafturn-member"
version = "0.1.0"

[[package]]
name = "itoa"
version = "1.0.15"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "4a5f13b858c8d314ee3e8f639011f7ccefe71f97f96e50151fb991f267928e2c"
"#;

    #[test]
    fn crates_io_packages_are_vendored_by_checksum() {
        let sources = sources(LOCK).unwrap();
        let sources = sources.as_array().unwrap();
        assert_eq!(
            sources.len(),
            3,
            "an archive and its checksum file, then the config"
        );
        assert_eq!(
            sources[0]["url"],
            "https://static.crates.io/crates/itoa/itoa-1.0.15.crate"
        );
        assert_eq!(sources[0]["dest"], "cargo/vendor/itoa-1.0.15");
        let checksum: Value =
            serde_json::from_str(sources[1]["contents"].as_str().unwrap()).unwrap();
        assert_eq!(
            checksum,
            json!({ "package": "4a5f13b858c8d314ee3e8f639011f7ccefe71f97f96e50151fb991f267928e2c", "files": {} })
        );
        assert!(
            sources[2]["contents"]
                .as_str()
                .unwrap()
                .contains("replace-with = \"vendored-sources\"")
        );
    }

    #[test]
    fn other_sources_and_unpinned_packages_are_refused() {
        let git = LOCK.replace(
            "registry+https://github.com/rust-lang/crates.io-index",
            "git+https://example.invalid/itoa#abc",
        );
        assert!(matches!(sources(&git), Err(SourcesError::Source(..))));
        let unpinned = LOCK.replace("checksum = ", "# checksum = ");
        assert_eq!(
            sources(&unpinned),
            Err(SourcesError::Unpinned("itoa 1.0.15".to_owned()))
        );
        assert!(matches!(sources("[[package]"), Err(SourcesError::Lock(_))));
    }

    #[test]
    fn the_workspace_lock_vendors_completely() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap();
        let lock = std::fs::read_to_string(root.join("Cargo.lock")).unwrap();
        let sources = sources(&lock).unwrap();
        let archives = sources
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["type"] == "archive")
            .count();
        assert_eq!(
            archives,
            lock.matches(&format!("source = \"{CRATES_IO}\"")).count()
        );
    }
}
