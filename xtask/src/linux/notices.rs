//! The third-party notices a binary release must carry: every crate linked
//! into the shipped programs, its licence expression and its own licence
//! files, read from `cargo metadata`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde_json::Value;

/// The platform the Linux release is built for.
pub const TARGET: &str = "x86_64-unknown-linux-gnu";

/// Why the notices could not be gathered.
#[derive(Debug, thiserror::Error)]
pub enum NoticeError {
    /// `cargo metadata` failed or printed something unexpected.
    #[error("cargo metadata: {0}")]
    Metadata(String),
    /// A package named as shipped is not in the workspace.
    #[error("{0} is not a workspace package")]
    Unknown(String),
    /// A crate's directory or licence file could not be read.
    #[error("{path}: {message}")]
    Io {
        /// The file or directory.
        path: String,
        /// What the system reported.
        message: String,
    },
    /// A crate gives neither a licence expression nor a licence file.
    #[error("{0} declares no licence")]
    Unlicensed(String),
}

/// Runs `cargo metadata` for the Linux target in the workspace at `root`.
pub fn metadata(root: &Path) -> Result<Value, NoticeError> {
    metadata_for(root, TARGET)
}

/// Runs `cargo metadata` for the release target.
pub(crate) fn metadata_for(root: &Path, target: &str) -> Result<Value, NoticeError> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = std::process::Command::new(cargo)
        .current_dir(root)
        .args([
            "metadata",
            "--locked",
            "--format-version",
            "1",
            "--filter-platform",
            target,
        ])
        .output()
        .map_err(|error| NoticeError::Metadata(error.to_string()))?;
    if !output.status.success() {
        return Err(NoticeError::Metadata(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(|error| NoticeError::Metadata(error.to_string()))
}

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// Whether a package only runs at build time: a procedural macro.
fn build_only(package: &Value) -> bool {
    let targets = list(package, "targets");
    !targets.is_empty()
        && targets
            .iter()
            .all(|target| list(target, "kind").iter().any(|kind| kind == "proc-macro"))
}

/// Whether a file in a crate's root directory is one of its licence texts.
fn is_licence_file(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    [
        "LICENSE",
        "LICENCE",
        "COPYING",
        "COPYRIGHT",
        "NOTICE",
        "UNLICENSE",
    ]
    .iter()
    .any(|stem| upper.starts_with(stem))
}

/// The crates linked into the workspace packages `shipped`: everything they
/// reach through normal dependencies, except workspace packages (which carry
/// Leafturn's own licence) and procedural macros (which run only at build
/// time).
fn linked<'a>(metadata: &'a Value, shipped: &[&str]) -> Result<Vec<&'a Value>, NoticeError> {
    let packages: BTreeMap<&str, &Value> = list(metadata, "packages")
        .iter()
        .map(|package| (field(package, "id"), package))
        .collect();
    let nodes: BTreeMap<&str, &Value> = metadata
        .get("resolve")
        .map_or(&[][..], |resolve| list(resolve, "nodes"))
        .iter()
        .map(|node| (field(node, "id"), node))
        .collect();
    let members: BTreeSet<&str> = list(metadata, "workspace_members")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let mut pending = Vec::new();
    for name in shipped {
        let id = members
            .iter()
            .find(|id| packages.get(*id).is_some_and(|p| field(p, "name") == *name))
            .ok_or_else(|| NoticeError::Unknown((*name).to_owned()))?;
        pending.push(*id);
    }
    let mut seen: BTreeSet<&str> = pending.iter().copied().collect();
    while let Some(id) = pending.pop() {
        let Some(node) = nodes.get(id) else { continue };
        for dependency in list(node, "deps") {
            let normal = list(dependency, "dep_kinds")
                .iter()
                .any(|kind| kind.get("kind").is_none_or(Value::is_null));
            let child = field(dependency, "pkg");
            if normal && seen.insert(child) {
                pending.push(child);
            }
        }
    }
    let mut linked: Vec<&Value> = seen
        .into_iter()
        .filter(|id| !members.contains(id))
        .filter_map(|id| packages.get(id).copied())
        .filter(|package| !build_only(package))
        .collect();
    linked.sort_by_key(|package| (field(package, "name"), field(package, "version")));
    Ok(linked)
}

fn failed(path: &Path) -> impl FnOnce(std::io::Error) -> NoticeError + '_ {
    move |error| NoticeError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// The licence files of the crate in `directory`: those in its root, and the
/// `license-file` its manifest names, which may sit in a subdirectory.
fn licence_files(directory: &Path, declared: &str) -> Result<BTreeSet<String>, NoticeError> {
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(directory).map_err(failed(directory))? {
        let entry = entry.map_err(failed(directory))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_licence_file(&name) && entry.file_type().map_err(failed(&entry.path()))?.is_file() {
            names.insert(name);
        }
    }
    if !declared.is_empty() {
        names.insert(declared.to_owned());
    }
    Ok(names)
}

/// Renders the notices for the packages `shipped` from `metadata`. Identical
/// licence texts are printed once, under every crate that carries them.
pub fn render(metadata: &Value, shipped: &[&str]) -> Result<String, NoticeError> {
    let crates = linked(metadata, shipped)?;
    let mut texts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut out = format!(
        "Third-party notices\n===================\n\nLeafturn's {} link these {} crates. Each is listed with its licence\nexpression; the licence texts the crates ship follow, each printed once.\n\n",
        shipped.join(" and "),
        crates.len()
    );
    for package in &crates {
        let label = format!("{} {}", field(package, "name"), field(package, "version"));
        let licence = match (field(package, "license"), field(package, "license_file")) {
            ("", "") => return Err(NoticeError::Unlicensed(label)),
            ("", file) => format!("see {file}"),
            (expression, _) => expression.to_owned(),
        };
        let source = field(package, "repository");
        out.push_str(&format!("- {label}: {licence}"));
        if !source.is_empty() {
            out.push_str(&format!(" <{source}>"));
        }
        out.push('\n');
        let directory = Path::new(field(package, "manifest_path"))
            .parent()
            .unwrap_or(Path::new(""));
        for name in licence_files(directory, field(package, "license_file"))? {
            let path = directory.join(&name);
            let bytes = fs::read(&path).map_err(failed(&path))?;
            texts
                .entry(String::from_utf8_lossy(&bytes).trim().to_owned())
                .or_default()
                .insert(format!("{label} ({name})"));
        }
    }
    for (text, owners) in texts {
        out.push_str("\n----------------------------------------------------------------------\n");
        for owner in owners {
            out.push_str(&format!("{owner}\n"));
        }
        out.push('\n');
        out.push_str(&text);
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn package(dir: &Path, name: &str, license: &str, kind: &str) -> Value {
        let root = dir.join(name);
        fs::create_dir_all(&root).unwrap();
        json!({
            "id": format!("{name}-id"),
            "name": name,
            "version": "1.0.0",
            "license": license,
            "license_file": Value::Null,
            "repository": format!("https://example.invalid/{name}"),
            "manifest_path": root.join("Cargo.toml"),
            "targets": [{ "kind": [kind] }],
        })
    }

    fn node(name: &str, deps: &[(&str, Option<&str>)]) -> Value {
        json!({
            "id": format!("{name}-id"),
            "deps": deps.iter().map(|(dep, kind)| json!({
                "pkg": format!("{dep}-id"),
                "dep_kinds": [{ "kind": kind }],
            })).collect::<Vec<_>>(),
        })
    }

    fn workspace(dir: &Path) -> Value {
        let mut packages = vec![
            package(dir, "app", "MIT", "bin"),
            package(dir, "shared", "MIT OR Apache-2.0", "lib"),
            package(dir, "macro", "MIT", "proc-macro"),
            package(dir, "devonly", "MIT", "lib"),
            package(dir, "builder", "MIT", "lib"),
        ];
        packages[1]["repository"] = Value::Null;
        fs::write(dir.join("shared/LICENSE-MIT"), "MIT text\n").unwrap();
        fs::write(dir.join("shared/COPYING"), "same text").unwrap();
        fs::write(dir.join("shared/README"), "not a licence").unwrap();
        fs::create_dir(dir.join("shared/LICENSES")).unwrap();
        fs::write(dir.join("builder/LICENSE"), "same text\n").unwrap();
        json!({
            "packages": packages,
            "workspace_members": ["app-id"],
            "resolve": { "nodes": [
                node("app", &[("shared", None), ("macro", None), ("devonly", Some("dev")), ("builder", Some("build"))]),
                node("shared", &[("app", None)]),
            ]},
        })
    }

    #[test]
    fn notices_cover_linked_crates_and_print_each_text_once() {
        let dir = tempfile::tempdir().unwrap();
        let notices = render(&workspace(dir.path()), &["app"]).unwrap();
        assert!(
            notices.contains("Leafturn's app link these 1 crates."),
            "{notices}"
        );
        assert!(
            notices.contains("- shared 1.0.0: MIT OR Apache-2.0\n"),
            "{notices}"
        );
        for absent in [
            "macro 1.0.0",
            "devonly",
            "builder",
            "- app ",
            "not a licence",
        ] {
            assert!(!notices.contains(absent), "{absent} in {notices}");
        }
        assert_eq!(notices.matches("same text").count(), 1);
        assert!(
            notices.contains("shared 1.0.0 (COPYING)\n\nsame text\n"),
            "{notices}"
        );
        assert!(
            notices.contains("shared 1.0.0 (LICENSE-MIT)\n\nMIT text\n"),
            "{notices}"
        );
    }

    #[test]
    fn licence_files_and_missing_licences_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let mut metadata = workspace(dir.path());
        metadata["packages"][1]["license"] = Value::Null;
        fs::write(
            dir.path().join("shared/LICENSES/Custom.txt"),
            "custom terms",
        )
        .unwrap();
        metadata["packages"][1]["license_file"] = json!("LICENSES/Custom.txt");
        let notices = render(&metadata, &["app"]).unwrap();
        assert!(
            notices.contains("shared 1.0.0 (LICENSES/Custom.txt)\n\ncustom terms\n"),
            "{notices}"
        );
        assert!(
            notices.contains("- shared 1.0.0: see LICENSES/Custom.txt\n"),
            "{notices}"
        );
        metadata["packages"][1]["license_file"] = json!("LICENSES/Gone.txt");
        let gone = render(&metadata, &["app"]).unwrap_err().to_string();
        assert!(gone.contains("Gone.txt: "), "{gone}");
        metadata["packages"][1]["license_file"] = Value::Null;
        assert_eq!(
            render(&metadata, &["app"]).unwrap_err().to_string(),
            "shared 1.0.0 declares no licence"
        );
        metadata["packages"][1]["license"] = json!("MIT");
        metadata["packages"][1]["manifest_path"] = json!(dir.path().join("absent/Cargo.toml"));
        let absent = render(&metadata, &["app"]).unwrap_err().to_string();
        assert!(absent.contains("absent: "), "{absent}");
        assert_eq!(
            render(&metadata, &["ghost"]).unwrap_err().to_string(),
            "ghost is not a workspace package"
        );
    }

    #[test]
    fn the_workspace_metadata_lists_the_readers_crates() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let notices = render(&metadata(root).unwrap(), &["lt-app", "lt-archive-worker"]).unwrap();
        assert!(
            notices.contains("- url "),
            "lt-platform's URL parser is linked"
        );
        assert!(
            !notices.contains("- lt-core "),
            "workspace crates carry Leafturn's licence"
        );
        let empty = tempfile::tempdir().unwrap();
        for outside in [empty.path(), Path::new("/nonexistent")] {
            let error = metadata(outside).unwrap_err().to_string();
            assert!(error.starts_with("cargo metadata: "), "{error}");
        }
    }
}
