//! The ledger rules that CI enforces on the checked-in file.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

use super::model::{Ledger, PLATFORMS, Row, Tier};

/// The latest milestone a row of each tier may be pending on.
pub const DEADLINES: [(Tier, &str); 2] = [(Tier::P0, "phase-1"), (Tier::P1, "phase-2")];

/// A roadmap milestone from `forge.project.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Milestone {
    /// Stable milestone ID.
    pub id: String,
    /// Whether the milestone is complete.
    pub done: bool,
}

#[derive(Deserialize)]
struct Forge {
    v1: ForgeV1,
}

#[derive(Deserialize)]
struct ForgeV1 {
    milestones: Vec<Milestone>,
}

/// What `cargo metadata --no-deps` prints, as far as the rules need it.
#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    manifest_path: PathBuf,
    features: BTreeMap<String, Vec<String>>,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Target {
    kind: Vec<String>,
    name: String,
    src_path: PathBuf,
    /// Whether a test run builds the target with the test harness.
    test: bool,
    #[serde(default, rename = "required-features")]
    required_features: Vec<String>,
}

/// Failure to read the workspace facts the rules need.
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    /// A file or directory could not be read.
    #[error("{path}: {source}")]
    Io {
        /// What was being read.
        path: String,
        /// Underlying error.
        source: std::io::Error,
    },
    /// A manifest is not valid TOML of the expected shape.
    #[error("{path}: {source}")]
    Toml {
        /// The manifest.
        path: String,
        /// Underlying error.
        source: toml::de::Error,
    },
    /// A member crate's source file is not valid Rust.
    #[error("{path}: {source}")]
    Rust {
        /// The source file.
        path: String,
        /// Underlying error.
        source: syn::Error,
    },
    /// Cargo could not describe the workspace.
    #[error("`cargo metadata` failed in {root}: {message}")]
    Cargo {
        /// The directory it ran in.
        root: String,
        /// Why it could not start, or what it printed.
        message: String,
    },
    /// Cargo's description of the workspace is not the JSON this reads.
    #[error("unexpected `cargo metadata` output: {0}")]
    Metadata(#[from] serde_json::Error),
}

/// The workspace facts ledger rows refer to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
    /// Workspace root.
    pub root: PathBuf,
    /// Member crates by package name.
    pub crates: BTreeMap<String, Member>,
    /// Roadmap milestones in roadmap order.
    pub milestones: Vec<Milestone>,
}

/// A workspace member crate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    /// The directory of its manifest, as Cargo spells it.
    pub directory: PathBuf,
    /// Root source files of the targets whose `#[test]` functions a plain
    /// test run registers.
    pub targets: BTreeSet<PathBuf>,
}

fn read(path: &Path) -> Result<String, WorkspaceError> {
    fs::read_to_string(path).map_err(io(path))
}

fn parse<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, WorkspaceError> {
    toml::from_str(&read(path)?).map_err(|source| WorkspaceError::Toml {
        path: path.display().to_string(),
        source,
    })
}

impl Workspace {
    /// Reads member crates and their targets from Cargo, and milestones
    /// from `forge.project.toml`.
    pub fn load(root: &Path) -> Result<Self, WorkspaceError> {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        Self::load_with(root, &cargo)
    }

    /// Cargo decides what a package's targets are (explicit tables, discovery
    /// and the switches on both), so its answer is used instead of the
    /// manifests. `--no-deps` keeps it to the members and off the network.
    fn load_with(root: &Path, cargo: &OsStr) -> Result<Self, WorkspaceError> {
        let failed = |message: String| WorkspaceError::Cargo {
            root: root.display().to_string(),
            message,
        };
        let output = Command::new(cargo)
            .args([
                "metadata",
                "--no-deps",
                "--offline",
                "--manifest-path",
                "Cargo.toml",
                "--format-version",
                "1",
            ])
            .current_dir(root)
            .output()
            .map_err(|error| failed(error.to_string()))?;
        if !output.status.success() {
            return Err(failed(
                String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            ));
        }
        let metadata: Metadata = serde_json::from_slice(&output.stdout)?;
        let mut crates = BTreeMap::new();
        for package in metadata.packages {
            let manifest: toml::Table = parse(&package.manifest_path)?;
            let directory = package
                .manifest_path
                .parent()
                .expect("a manifest has a parent directory")
                .to_owned();
            let defaults = default_features(&package.features);
            let targets = package
                .targets
                .into_iter()
                .filter(|target| registers_tests(target, &manifest, &defaults))
                .map(|target| target.src_path)
                .collect();
            crates.insert(package.name, Member { directory, targets });
        }
        let forge: Forge = parse(&root.join("forge.project.toml"))?;
        Ok(Self {
            root: root.to_owned(),
            crates,
            milestones: forge.v1.milestones,
        })
    }

    /// Names of the tests a member crate runs on every lane: functions with
    /// a `test` attribute, in a source file that a tested target reaches
    /// through `mod` declarations, not ignored, and with no `cfg_attr` or
    /// `cfg` other than `cfg(test)` on them, on a module above them or at
    /// the top of a file on the way. Files are parsed, so a name in a
    /// comment or string, in a file no target includes, or in a module that
    /// is compiled out, is not a test.
    fn test_names(&self, name: &str) -> Result<Option<BTreeSet<String>>, WorkspaceError> {
        let Some(member) = self.crates.get(name) else {
            return Ok(None);
        };
        let mut tests = BTreeSet::new();
        for root in &member.targets {
            collect_tests(root, &mut tests)?;
        }
        Ok(Some(tests))
    }
}

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> WorkspaceError + '_ {
    move |source| WorkspaceError::Io {
        path: path.display().to_string(),
        source,
    }
}

/// Package features enabled by Cargo's default feature and its local edges.
fn default_features(features: &BTreeMap<String, Vec<String>>) -> BTreeSet<&str> {
    let mut enabled = BTreeSet::new();
    let mut pending = vec!["default"];
    while let Some(feature) = pending.pop() {
        if let Some(implied) = features.get(feature)
            && enabled.insert(feature)
        {
            pending.extend(implied.iter().map(String::as_str));
        }
    }
    enabled
}

/// Whether a plain `cargo nextest run` registers the `#[test]` functions of
/// `target`: Cargo builds it for testing, it needs no feature that is off by
/// default, and its manifest table leaves the libtest harness on. Cargo's
/// metadata does not carry the harness switch, so that is read from the
/// manifest table of the target's kind and name.
fn registers_tests(target: &Target, manifest: &toml::Table, defaults: &BTreeSet<&str>) -> bool {
    let harness_off =
        |table: &toml::Value| table.get("harness").and_then(toml::Value::as_bool) == Some(false);
    let without_harness = match target.kind.first().map(String::as_str) {
        Some(kind @ ("bin" | "test" | "example" | "bench")) => manifest
            .get(kind)
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .any(|table| {
                table.get("name").and_then(toml::Value::as_str) == Some(target.name.as_str())
                    && harness_off(table)
            }),
        _ => manifest.get("lib").is_some_and(harness_off),
    };
    target.test
        && !without_harness
        && target
            .required_features
            .iter()
            .all(|feature| defaults.contains(feature.as_str()))
}

/// Adds the tests of a source file whose out-of-line child modules live
/// beside it: a target root, a `mod.rs`, or a file named by `#[path]`.
fn collect_tests(file: &Path, tests: &mut BTreeSet<String>) -> Result<(), WorkspaceError> {
    let children = file
        .parent()
        .expect("a source file has a parent directory")
        .to_owned();
    collect_file(file, &children, tests)
}

/// Adds the tests of one source file, following its `mod` declarations.
/// `children` is the directory its out-of-line child modules live in.
fn collect_file(
    file: &Path,
    children: &Path,
    tests: &mut BTreeSet<String>,
) -> Result<(), WorkspaceError> {
    let parsed = syn::parse_file(&read(file)?).map_err(|source| WorkspaceError::Rust {
        path: file.display().to_string(),
        source,
    })?;
    // `#![cfg(...)]` at the top of a file gates everything in it, and a
    // target with `#![no_main]` has no harness to register a test with.
    let no_main = parsed
        .attrs
        .iter()
        .any(|attribute| attribute.path().is_ident("no_main"));
    if no_main || !unconditional(&parsed.attrs) {
        return Ok(());
    }
    let beside = file.parent().expect("a source file has a parent directory");
    collect_items(&parsed.items, beside, children, tests)
}

/// `paths` is the directory a `#[path]` attribute on one of `items` is
/// relative to: the file's own directory at its top level, and `children`
/// inside an inline module.
fn collect_items(
    items: &[syn::Item],
    paths: &Path,
    children: &Path,
    tests: &mut BTreeSet<String>,
) -> Result<(), WorkspaceError> {
    for item in items {
        match item {
            syn::Item::Fn(function) if unconditional(&function.attrs) => {
                // Only the built-in attribute counts: `#[tokio::test]` and
                // its kind may well register a test, but `#[rustfmt::test]`
                // does not, and a path cannot tell the two apart.
                let has = |name: &str| {
                    function
                        .attrs
                        .iter()
                        .any(|attribute| attribute.path().is_ident(name))
                };
                if has("test") && !has("ignore") {
                    tests.insert(function.sig.ident.to_string());
                }
            }
            syn::Item::Mod(module) if unconditional(&module.attrs) => {
                let name = module.ident.to_string();
                let explicit = module.attrs.iter().find_map(|attribute| {
                    let syn::Meta::NameValue(pair) = &attribute.meta else {
                        return None;
                    };
                    let syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(path),
                        ..
                    }) = &pair.value
                    else {
                        return None;
                    };
                    pair.path.is_ident("path").then(|| paths.join(path.value()))
                });
                let nested = children.join(&name);
                if let Some((_, inline)) = &module.content {
                    let directory = explicit.unwrap_or(nested);
                    collect_items(inline, &directory, &directory, tests)?;
                    continue;
                }
                let flat = children.join(format!("{name}.rs"));
                match explicit {
                    Some(file) => collect_tests(&file, tests)?,
                    None if flat.is_file() => collect_file(&flat, &nested, tests)?,
                    None => collect_tests(&nested.join("mod.rs"), tests)?,
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether an item is part of every test run as written: no `cfg` other than
/// `cfg(test)`, and no `cfg_attr`, whose effect depends on the lane.
fn unconditional(attributes: &[syn::Attribute]) -> bool {
    attributes.iter().all(|attribute| {
        let path = attribute.path();
        if path.is_ident("cfg_attr") {
            return false;
        }
        !path.is_ident("cfg")
            || attribute
                .parse_args::<syn::Ident>()
                .is_ok_and(|condition| condition == "test")
    })
}

/// Checks `ledger_text` against the README rules. An empty result means the ledger is valid.
///
/// Every violation names its row, so one run reports all of them.
pub fn validate(ledger_text: &str, workspace: &Workspace) -> Result<Vec<String>, WorkspaceError> {
    let ledger: Ledger = match toml::from_str(ledger_text) {
        Ok(ledger) => ledger,
        Err(error) => return Ok(vec![format!("schema: {}", error.message())]),
    };
    let mut violations = Vec::new();
    let mut ids = BTreeSet::new();
    let mut tests: BTreeMap<String, Option<BTreeSet<String>>> = BTreeMap::new();
    for row in &ledger.rows {
        let mut fail = |message: String| violations.push(format!("{}: {message}", row.id));
        if !ids.insert(row.id.as_str()) {
            fail("duplicate id".to_owned());
        }
        let namespaced = row
            .id
            .split_once('.')
            .is_some_and(|(namespace, name)| !namespace.is_empty() && !name.is_empty());
        if !namespaced {
            fail("id must be `<namespace>.<name>`".to_owned());
        }
        for (field, value) in [("source", &row.source), ("expected", &row.expected)] {
            if value.trim().is_empty() {
                fail(format!("`{field}` is empty"));
            }
        }
        if !workspace.crates.contains_key(&row.owner) {
            fail(format!("owner `{}` is not a workspace crate", row.owner));
        }
        for (field, lanes) in [
            ("platforms", &row.platforms),
            (
                "status.verified_on_platform",
                &row.status.verified_on_platform,
            ),
        ] {
            let unique: BTreeSet<&String> = lanes.iter().collect();
            if unique.len() != lanes.len() {
                fail(format!("`{field}` repeats a lane"));
            }
            for lane in lanes
                .iter()
                .filter(|lane| !PLATFORMS.contains(&lane.as_str()))
            {
                fail(format!("`{field}` names unknown lane `{lane}`"));
            }
        }
        if row.platforms.is_empty() {
            fail("`platforms` is empty".to_owned());
        }
        for lane in row
            .status
            .verified_on_platform
            .iter()
            .filter(|lane| !row.platforms.contains(lane))
        {
            fail(format!("verified on `{lane}`, which is not in `platforms`"));
        }
        for message in evidence_violations(row, &workspace.milestones) {
            fail(message);
        }
        for test in &row.tests {
            if let Some(message) = unresolved(test, workspace, &mut tests)? {
                fail(message);
            }
        }
    }
    Ok(violations)
}

/// The tests-or-pending rule and its bound.
fn evidence_violations(row: &Row, milestones: &[Milestone]) -> Vec<String> {
    let mut violations = Vec::new();
    let deadline = DEADLINES
        .iter()
        .find(|(tier, _)| *tier == row.tier)
        .map(|(_, milestone)| *milestone);
    match (&row.status.pending, row.tests.is_empty(), deadline) {
        (None, true, Some(_)) => {
            violations.push(format!(
                "{} row needs a test id or `status.pending`",
                row.tier.as_str()
            ));
        }
        (Some(_), false, _) => {
            violations.push("has tests, so `status.pending` must be removed".to_owned())
        }
        _ => {}
    }
    if let Some(pending) = &row.status.pending {
        let position = |id: &str| milestones.iter().position(|milestone| milestone.id == id);
        match position(pending) {
            None => violations.push(format!("pending on unknown milestone `{pending}`")),
            Some(index) if milestones[index].done => {
                violations.push(format!(
                    "pending on `{pending}`, which is done: add the test or re-plan the row"
                ));
            }
            Some(index) => {
                if let Some(limit) =
                    deadline.filter(|limit| position(limit).is_none_or(|latest| index > latest))
                {
                    violations.push(format!(
                        "{} row is pending on `{pending}`, later than `{limit}`",
                        row.tier.as_str()
                    ));
                }
            }
        }
    }
    let measured = row.status.behaviour_matches || !row.status.verified_on_platform.is_empty();
    if measured && row.tests.is_empty() {
        violations.push("claims a measured outcome without a test id".to_owned());
    }
    violations
}

fn unresolved(
    test: &str,
    workspace: &Workspace,
    tests: &mut BTreeMap<String, Option<BTreeSet<String>>>,
) -> Result<Option<String>, WorkspaceError> {
    if let Some(trace) = test.strip_prefix("replay:") {
        let plain = !trace.is_empty()
            && trace
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        let path = workspace
            .root
            .join("oracle/traces")
            .join(trace)
            .join("trace.json");
        let found = plain && path.is_file();
        return Ok((!found)
            .then(|| format!("`{test}` does not resolve to oracle/traces/{trace}/trace.json")));
    }
    let Some((name, function)) = test
        .strip_prefix("test:")
        .and_then(|rest| rest.split_once("::"))
    else {
        return Ok(Some(format!(
            "`{test}` is neither `test:<crate>::<fn>` nor `replay:<trace>`"
        )));
    };
    if !tests.contains_key(name) {
        tests.insert(name.to_owned(), workspace.test_names(name)?);
    }
    Ok(match &tests[name] {
        None => Some(format!(
            "`{test}` names `{name}`, which is not a workspace crate"
        )),
        Some(declared) if !declared.contains(function) => Some(format!(
            "`{test}` does not resolve: no test `{function}` that every lane runs in `{name}`"
        )),
        Some(_) => None,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::ledger::model::{self, tests::row};

    pub(crate) struct Fixture {
        pub(crate) workspace: Workspace,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.workspace.root).unwrap();
        }
    }

    const FORGE: &str = "[v1]\n[[v1.milestones]]\nid = \"scaffold\"\ndone = true\n[[v1.milestones]]\nid = \"spike-f\"\ndone = false\n\
        [[v1.milestones]]\nid = \"phase-1\"\ndone = false\n[[v1.milestones]]\nid = \"phase-2\"\ndone = false\n[[v1.milestones]]\nid = \"phase-3\"\ndone = false\n";

    /// The manifest of a member Cargo accepts.
    pub(crate) fn package(name: &str) -> String {
        format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n")
    }

    pub(crate) fn fixture(name: &str) -> Fixture {
        let root =
            std::env::temp_dir().join(format!("xtask-validate-{name}-{}", std::process::id()));
        fs::create_dir_all(root.join("crates/lt-core/src/deep")).unwrap();
        fs::create_dir_all(root.join("crates/lt-core/target")).unwrap();
        fs::create_dir_all(root.join("xtask/src")).unwrap();
        fs::create_dir_all(root.join("oracle/traces/odd-spread")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\", \"xtask\"]\nresolver = \"3\"\n",
        )
        .unwrap();
        let core = root.join("crates/lt-core");
        for folder in [
            "src/deep/inner",
            "src/deep/side",
            "src/deep/plain",
            "src/bin",
            "tests/suite",
        ] {
            fs::create_dir_all(core.join(folder)).unwrap();
        }
        for (file, text) in [
            (
                "src/lib.rs",
                "mod deep;\n#[cfg(any())]\nmod never;\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn in_test_module() {}\n}\n",
            ),
            (
                "src/deep/mod.rs",
                "#[test]\n// plain\nfn next_turns() {}\nfn mix() {}\n// #[test]\n// fn quoted() {}\n#[test]\nfn other() {}\nfn after_other() {}\nconst S: &str = \"fn in_string() {}\";\nconst R: &str = r#\"\n#[test]\nfn in_raw_string() {}\n\"#;\nmod tests {\n    #[test]\n    fn nested() {}\n    #[tokio::test]\n    async fn on_a_runtime() {}\n    #[rustfmt::test]\n    fn tool_attribute() {}\n}\n#[test]\n#[ignore]\nfn skipped() {}\n#[cfg(windows)]\n#[test]\nfn windows_only() {}\nmod inner;\n#[path = \"elsewhere.rs\"]\nmod renamed;\n#[cfg_attr(windows, ignore)]\n#[test]\nfn sometimes() {}\n#[path = \"side\"]\nmod inline {\n    mod placed;\n}\nmod plain {\n    #[path = \"deeper.rs\"]\n    mod relocated;\n}\nmod gated;\n",
            ),
            (
                "src/deep/inner.rs",
                "mod leaf;\n#[test]\nfn inner_test() {}\n",
            ),
            ("src/deep/inner/leaf.rs", "#[test]\nfn leaf_test() {}\n"),
            ("src/deep/elsewhere.rs", "#[test]\nfn by_path() {}\n"),
            (
                "src/deep/gated.rs",
                "#![cfg(any())]\n#[test]\nfn gated_file() {}\n",
            ),
            ("src/deep/side/placed.rs", "#[test]\nfn placed_test() {}\n"),
            (
                "src/deep/plain/deeper.rs",
                "#[test]\nfn relocated_test() {}\n",
            ),
            ("src/never.rs", "#[test]\nfn compiled_out() {}\n"),
            ("src/orphan.rs", "#[test]\nfn orphaned() {}\n"),
            (
                "src/bin/tool.rs",
                "#[test]\nfn bin_test() {}\nfn main() {}\n",
            ),
            ("tests/it.rs", "#[test]\nfn integration() {}\n"),
            (
                "tests/bare.rs",
                "#![no_main]\n#[test]\nfn without_harness() {}\n",
            ),
            ("tests/suite/main.rs", "#[test]\nfn suite_test() {}\n"),
        ] {
            fs::write(core.join(file), text).unwrap();
        }
        fs::write(
            core.join("Cargo.toml"),
            format!(
                "{}\n[[test]]\nname = \"odd\"\npath = \"checks/odd.rs\"\n",
                package("lt-core")
            ),
        )
        .unwrap();
        fs::create_dir_all(core.join("checks")).unwrap();
        fs::write(core.join("checks/odd.rs"), "#[test]\nfn odd_path() {}\n").unwrap();
        fs::write(
            root.join("crates/lt-core/target/stale.rs"),
            "fn built_only() {}\n",
        )
        .unwrap();
        fs::write(root.join("xtask/Cargo.toml"), package("xtask")).unwrap();
        fs::write(root.join("xtask/src/lib.rs"), "").unwrap();
        fs::write(root.join("oracle/traces/odd-spread/trace.json"), "{}").unwrap();
        fs::write(root.join("forge.project.toml"), FORGE).unwrap();
        Fixture {
            workspace: Workspace::load(&root).unwrap(),
        }
    }

    fn violations(fixture: &Fixture, rows: &[Row]) -> Vec<String> {
        validate(&model::render("", rows), &fixture.workspace).unwrap()
    }

    fn pending(id: &str, tier: Tier, milestone: &str) -> Row {
        let mut row = row(id, tier);
        row.status.pending = Some(milestone.to_owned());
        row
    }

    #[test]
    fn workspace_lists_member_crates_and_milestones() {
        let fixture = fixture("load");
        assert_eq!(
            fixture.workspace.crates.keys().collect::<Vec<_>>(),
            ["lt-core", "xtask"]
        );
        assert_eq!(
            fixture.workspace.milestones[0],
            Milestone {
                id: "scaffold".to_owned(),
                done: true
            }
        );
        let root = &fixture.workspace.root;
        let cargo_refuses = |root: &Path| match Workspace::load(root) {
            Err(WorkspaceError::Cargo { message, .. }) => !message.is_empty(),
            _ => false,
        };
        fs::write(root.join("forge.project.toml"), "not toml").unwrap();
        assert!(matches!(
            Workspace::load(root),
            Err(WorkspaceError::Toml { .. })
        ));
        fs::remove_file(root.join("forge.project.toml")).unwrap();
        assert!(matches!(
            Workspace::load(root),
            Err(WorkspaceError::Io { .. })
        ));
        fs::write(root.join("xtask/Cargo.toml"), "[lib]\n").unwrap();
        assert!(cargo_refuses(root), "a member without a package");
        fs::write(root.join("xtask/Cargo.toml"), "not toml").unwrap();
        assert!(cargo_refuses(root), "a manifest that is not TOML");
        fs::remove_file(root.join("Cargo.toml")).unwrap();
        assert!(cargo_refuses(root), "no workspace manifest");
        let error = Workspace::load_with(root, OsStr::new("no-such-cargo-for-this-test"))
            .unwrap_err()
            .to_string();
        assert!(error.starts_with("`cargo metadata` failed in "), "{error}");
    }

    #[test]
    fn a_missing_manifest_does_not_select_an_ancestor_workspace() {
        let fixture = fixture("ancestor");
        let root = fixture.workspace.root.join("nested");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("forge.project.toml"), FORGE).unwrap();
        assert!(matches!(
            Workspace::load(&root),
            Err(WorkspaceError::Cargo { .. })
        ));
    }

    #[test]
    fn rows_with_tests_or_a_bounded_pending_milestone_pass() {
        let fixture = fixture("pass");
        let mut tested = row("cmd.Next", Tier::P0);
        tested.tests = vec![
            "test:lt-core::next_turns".to_owned(),
            "replay:odd-spread".to_owned(),
        ];
        tested.status.behaviour_matches = true;
        tested.status.verified_on_platform = vec!["x11".to_owned()];
        let rows = [
            tested,
            pending("cmd.Prev", Tier::P0, "phase-1"),
            pending("cmd.Early", Tier::P0, "spike-f"),
            pending("cfg.A.B", Tier::P1, "phase-2"),
            pending("cfg.A.Later", Tier::P2, "phase-3"),
            row("api.nv.X", Tier::P2),
            row("cfg.Susie.X", Tier::P3),
        ];
        assert_eq!(violations(&fixture, &rows), Vec::<String>::new());
    }

    #[test]
    fn reading_and_library_rows_need_tests_or_pending_but_not_both() {
        let fixture = fixture("evidence");
        let mut both = pending("cmd.Both", Tier::P1, "phase-2");
        both.tests = vec!["test:lt-core::next_turns".to_owned()];
        let rows = [row("cmd.Bare", Tier::P0), row("cfg.Bare", Tier::P1), both];
        assert_eq!(
            violations(&fixture, &rows),
            [
                "cmd.Bare: P0 row needs a test id or `status.pending`",
                "cfg.Bare: P1 row needs a test id or `status.pending`",
                "cmd.Both: has tests, so `status.pending` must be removed",
            ]
        );
    }

    #[test]
    fn pending_is_bounded_by_open_milestones_and_tier_deadlines() {
        let fixture = fixture("pending");
        let rows = [
            pending("a.unknown", Tier::P0, "someday"),
            pending("a.done", Tier::P1, "scaffold"),
            pending("a.late0", Tier::P0, "phase-2"),
            pending("a.late1", Tier::P1, "phase-3"),
        ];
        assert_eq!(
            violations(&fixture, &rows),
            [
                "a.unknown: pending on unknown milestone `someday`",
                "a.done: pending on `scaffold`, which is done: add the test or re-plan the row",
                "a.late0: P0 row is pending on `phase-2`, later than `phase-1`",
                "a.late1: P1 row is pending on `phase-3`, later than `phase-2`",
            ]
        );
        let mut closed = fixture.workspace.clone();
        closed
            .milestones
            .iter_mut()
            .for_each(|milestone| milestone.done |= milestone.id == "phase-1");
        let text = model::render("", &[pending("a.b", Tier::P0, "phase-1")]);
        assert_eq!(
            validate(&text, &closed).unwrap(),
            ["a.b: pending on `phase-1`, which is done: add the test or re-plan the row"]
        );
        closed
            .milestones
            .retain(|milestone| milestone.id != "phase-1");
        let text = model::render("", &[pending("a.b", Tier::P0, "spike-f")]);
        assert_eq!(
            validate(&text, &closed).unwrap(),
            ["a.b: P0 row is pending on `spike-f`, later than `phase-1`"]
        );
    }

    #[test]
    fn measured_outcomes_need_a_test_id() {
        let fixture = fixture("measured");
        let mut matches = row("api.a", Tier::P2);
        matches.status.behaviour_matches = true;
        let mut verified = row("api.b", Tier::P3);
        verified.status.verified_on_platform = vec!["macos".to_owned()];
        assert_eq!(
            violations(&fixture, &[matches, verified]),
            [
                "api.a: claims a measured outcome without a test id",
                "api.b: claims a measured outcome without a test id"
            ]
        );
    }

    #[test]
    fn test_ids_must_resolve_to_a_function_or_a_trace() {
        let fixture = fixture("resolve");
        let mut row = row("api.a", Tier::P2);
        row.tests = [
            "test:lt-core::next_turns",
            "test:lt-core::other",
            "test:lt-core::mix",
            "test:lt-core::quoted",
            "test:lt-core::after_other",
            "test:lt-core::in_string",
            "test:lt-core::in_raw_string",
            "test:lt-core::nested",
            "test:lt-core::in_test_module",
            "test:lt-core::inner_test",
            "test:lt-core::leaf_test",
            "test:lt-core::by_path",
            "test:lt-core::placed_test",
            "test:lt-core::relocated_test",
            "test:lt-core::bin_test",
            "test:lt-core::integration",
            "test:lt-core::suite_test",
            "test:lt-core::odd_path",
            "test:lt-core::skipped",
            "test:lt-core::sometimes",
            "test:lt-core::windows_only",
            "test:lt-core::on_a_runtime",
            "test:lt-core::tool_attribute",
            "test:lt-core::without_harness",
            "test:lt-core::compiled_out",
            "test:lt-core::gated_file",
            "test:lt-core::orphaned",
            "test:lt-core::missing",
            "test:lt-core::built_only",
            "test:lt-ui::x",
            "replay:absent",
            "replay:../odd-spread",
            "next_turns",
            "test:lt-core",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(
            violations(&fixture, &[row]),
            [
                "api.a: `test:lt-core::mix` does not resolve: no test `mix` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::quoted` does not resolve: no test `quoted` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::after_other` does not resolve: no test `after_other` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::in_string` does not resolve: no test `in_string` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::in_raw_string` does not resolve: no test `in_raw_string` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::skipped` does not resolve: no test `skipped` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::sometimes` does not resolve: no test `sometimes` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::windows_only` does not resolve: no test `windows_only` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::on_a_runtime` does not resolve: no test `on_a_runtime` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::tool_attribute` does not resolve: no test `tool_attribute` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::without_harness` does not resolve: no test `without_harness` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::compiled_out` does not resolve: no test `compiled_out` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::gated_file` does not resolve: no test `gated_file` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::orphaned` does not resolve: no test `orphaned` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::missing` does not resolve: no test `missing` that every lane runs in `lt-core`",
                "api.a: `test:lt-core::built_only` does not resolve: no test `built_only` that every lane runs in `lt-core`",
                "api.a: `test:lt-ui::x` names `lt-ui`, which is not a workspace crate",
                "api.a: `replay:absent` does not resolve to oracle/traces/absent/trace.json",
                "api.a: `replay:../odd-spread` does not resolve to oracle/traces/../odd-spread/trace.json",
                "api.a: `next_turns` is neither `test:<crate>::<fn>` nor `replay:<trace>`",
                "api.a: `test:lt-core` is neither `test:<crate>::<fn>` nor `replay:<trace>`",
            ]
        );
    }

    #[test]
    fn a_crate_source_that_is_not_rust_fails_resolution_by_name() {
        let fixture = fixture("unparsable");
        fs::write(
            fixture
                .workspace
                .root
                .join("crates/lt-core/src/deep/inner.rs"),
            "fn {",
        )
        .unwrap();
        let mut row = row("api.a", Tier::P2);
        row.tests = vec!["test:lt-core::next_turns".to_owned()];
        let error = validate(&model::render("", &[row]), &fixture.workspace).unwrap_err();
        assert!(error.to_string().contains("inner.rs: "), "{error}");
    }

    #[test]
    fn a_declared_module_without_a_file_fails_resolution_by_name() {
        let fixture = fixture("dangling");
        fs::remove_file(
            fixture
                .workspace
                .root
                .join("crates/lt-core/src/deep/mod.rs"),
        )
        .unwrap();
        let mut row = row("api.a", Tier::P2);
        row.tests = vec!["test:lt-core::in_test_module".to_owned()];
        let error = validate(&model::render("", &[row]), &fixture.workspace).unwrap_err();
        assert!(error.to_string().contains("mod.rs: "), "{error}");
    }

    #[test]
    fn a_test_targets_required_features_can_be_enabled_by_default() {
        let fixture = fixture("default-features");
        let root = &fixture.workspace.root;
        fs::write(
            root.join("crates/lt-core/Cargo.toml"),
            format!(
                "{}\n[features]\ndefault = [\"standard\"]\nstandard = [\"runtime\"]\nruntime = []\nextra = []\n\n\
                 [[test]]\nname = \"odd\"\npath = \"checks/odd.rs\"\nrequired-features = [\"runtime\"]\n\n\
                 [[test]]\nname = \"it\"\nrequired-features = [\"runtime\", \"extra\"]\n",
                package("lt-core")
            ),
        )
        .unwrap();
        let workspace = Workspace::load(root).unwrap();
        let tests = workspace.test_names("lt-core").unwrap().unwrap();
        assert!(tests.contains("odd_path"));
        assert!(!tests.contains("integration"));
    }

    #[test]
    fn only_targets_whose_harness_registers_tests_count() {
        let fixture = fixture("targets");
        let root = &fixture.workspace.root;
        let manifest = root.join("crates/lt-core/Cargo.toml");
        let listed = |workspace: &Workspace| {
            let member = &workspace.crates["lt-core"];
            member
                .targets
                .iter()
                .map(|target| {
                    target
                        .strip_prefix(&member.directory)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/")
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            listed(&fixture.workspace),
            [
                "checks/odd.rs",
                "src/bin/tool.rs",
                "src/lib.rs",
                "tests/bare.rs",
                "tests/it.rs",
                "tests/suite/main.rs",
            ]
        );

        // A library elsewhere shadows `src/lib.rs`; a binary that is not
        // tested, a test without the harness and a test behind a feature
        // register nothing. `tests/suite` is still discovered.
        fs::write(
            &manifest,
            format!(
                "{}\n[features]\nextra = []\n\n[lib]\npath = \"src/deep/mod.rs\"\n\n\
                 [[bin]]\nname = \"tool\"\ntest = false\n\n\
                 [[test]]\nname = \"it\"\nharness = false\n\n\
                 [[test]]\nname = \"odd\"\npath = \"checks/odd.rs\"\nrequired-features = [\"extra\"]\n",
                package("lt-core")
            ),
        )
        .unwrap();
        let workspace = Workspace::load(root).unwrap();
        assert_eq!(
            listed(&workspace),
            ["src/deep/mod.rs", "tests/bare.rs", "tests/suite/main.rs"]
        );
        let mut row = row("api.a", Tier::P2);
        row.tests = [
            "test:lt-core::next_turns",
            "test:lt-core::suite_test",
            "test:lt-core::in_test_module",
            "test:lt-core::bin_test",
            "test:lt-core::integration",
            "test:lt-core::odd_path",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(
            validate(&model::render("", &[row]), &workspace).unwrap(),
            ["in_test_module", "bin_test", "integration", "odd_path"].map(|name| format!(
                "api.a: `test:lt-core::{name}` does not resolve: no test `{name}` that every lane runs in `lt-core`"
            ))
        );

        fs::write(
            &manifest,
            format!("{}\n[lib]\nharness = false\n", package("lt-core")),
        )
        .unwrap();
        assert_eq!(
            listed(&Workspace::load(root).unwrap()),
            [
                "src/bin/tool.rs",
                "tests/bare.rs",
                "tests/it.rs",
                "tests/suite/main.rs"
            ]
        );
    }

    #[test]
    fn identity_owner_and_platform_fields_are_checked() {
        let fixture = fixture("fields");
        let mut odd = row("nodot", Tier::P2);
        odd.owner = "nv-core".to_owned();
        odd.source = " ".to_owned();
        odd.expected = String::new();
        odd.platforms = vec!["x11".to_owned(), "x11".to_owned(), "beos".to_owned()];
        odd.status.verified_on_platform = vec!["macos".to_owned()];
        odd.tests = vec!["test:lt-core::next_turns".to_owned()];
        let mut empty = row("a.b", Tier::P2);
        empty.platforms.clear();
        let rows = [odd, empty, row("a.b", Tier::P3), row(".x", Tier::P3)];
        assert_eq!(
            violations(&fixture, &rows),
            [
                "nodot: id must be `<namespace>.<name>`",
                "nodot: `source` is empty",
                "nodot: `expected` is empty",
                "nodot: owner `nv-core` is not a workspace crate",
                "nodot: `platforms` repeats a lane",
                "nodot: `platforms` names unknown lane `beos`",
                "nodot: verified on `macos`, which is not in `platforms`",
                "a.b: `platforms` is empty",
                "a.b: duplicate id",
                ".x: id must be `<namespace>.<name>`",
            ]
        );
    }

    #[test]
    fn a_row_with_two_owners_or_a_missing_field_fails_the_schema() {
        let fixture = fixture("schema");
        let text = model::render("", &[row("a.b", Tier::P2)]);
        let two_owners = text.replace("owner = \"lt-core\"", "owner = [\"lt-core\", \"lt-ui\"]");
        let messages = validate(&two_owners, &fixture.workspace).unwrap();
        assert!(
            messages.len() == 1
                && messages[0].starts_with("schema: ")
                && messages[0].contains("expected a string"),
            "{messages:?}"
        );
        let no_status = text.split("[rows.status]").next().unwrap();
        assert!(
            validate(no_status, &fixture.workspace).unwrap()[0].contains("missing field `status`")
        );
    }
}
